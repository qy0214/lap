/**
 * Query orchestration helpers shared by Content.vue and unit tests.
 *
 * - queryFingerprint produces a stable key for query parameters so identical
 *   requests can be de-duplicated and superseded requests can be cancelled.
 * - GroupedQueryCoordinator shares in-flight grouped query slices and cancels
 *   requests belonging to an older query fingerprint.
 * - CoalescedRefresh merges refresh bursts per key while keeping different
 *   keys independent.
 * - ContentQueryActivation keeps the content query from firing before the
 *   persisted library state has been restored.
 */

function stableStringify(value) {
  if (value === undefined) return 'null';
  if (value === null || typeof value !== 'object') {
    return JSON.stringify(value);
  }
  if (Array.isArray(value)) {
    return `[${value.map((item) => (item === undefined ? 'null' : stableStringify(item))).join(',')}]`;
  }
  const keys = Object.keys(value)
    .filter((key) => value[key] !== undefined)
    .sort();
  return `{${keys.map((key) => `${JSON.stringify(key)}:${stableStringify(value[key])}`).join(',')}}`;
}

/**
 * Canonical JSON for query parameters. `randomSeed` only changes the order of
 * random-sort results, not which files belong to the query, so it is ignored
 * for cache/de-duplication keys.
 */
export function queryFingerprint(params) {
  const normalized = { ...(params || {}) };
  delete normalized.randomSeed;
  return stableStringify(normalized);
}

export function isContentQueryReady(libConfig) {
  return Boolean(libConfig && libConfig._initialized);
}

export function folderViewQueryParams(folderPath, showSubfolderFiles) {
  return showSubfolderFiles
    ? { searchAllSubfolders: folderPath }
    : { searchFolder: folderPath };
}

export function hasFolderSyncChanges(result) {
  if (!result) return false;
  if (typeof result.current_folder_changed === 'boolean') return result.current_folder_changed;
  return (
    Number(result.new_file_count || 0) > 0
    || Number(result.updated_file_count || 0) > 0
    || Number(result.deleted_file_count || 0) > 0
    || Number(result.rename_count || 0) > 0
  );
}

/**
 * Gate a content query behind the library-state restore. While the library is
 * not initialized only a pending flag is recorded; once initialization flips
 * true the pending query runs exactly once.
 */
export class ContentQueryActivation {
  constructor(run) {
    this.run = run;
    this.pending = false;
  }

  request(initialized) {
    if (!initialized) {
      this.pending = true;
      return false;
    }
    this.run('request');
    return true;
  }

  hydrate(initialized) {
    if (initialized && this.pending) {
      this.pending = false;
      this.run('hydrated');
      return true;
    }
    return false;
  }
}

export class GroupedQueryCoordinator {
  /**
   * @param {{ fetchGroupedRows: Function, cancelQuery?: Function | null }} options
   */
  constructor({ fetchGroupedRows, cancelQuery = null }) {
    this.fetchGroupedRows = fetchGroupedRows;
    this.cancelQuery = cancelQuery;
    this.generation = 0;
    this.requestSeq = 0;
    this.currentFingerprint = null;
    this.inFlight = new Map();
    this.activeRequests = new Map();
  }

  request(params, offset, limit) {
    const fingerprint = queryFingerprint(params);
    const key = `${fingerprint}|${offset}|${limit}`;
    const existing = this.inFlight.get(key);
    if (existing && existing.generation === this.generation) {
      return existing.promise;
    }

    if (this.currentFingerprint !== fingerprint) {
      const previousFingerprint = this.currentFingerprint;
      this.generation += 1;
      this.currentFingerprint = fingerprint;
      this._cancelFingerprint(previousFingerprint);
    }

    const generation = this.generation;
    const requestId = `grouped-${++this.requestSeq}`;
    /** @type {{ generation: number, fingerprint: string, requestId: string, promise: Promise<any> | null }} */
    const entry = { generation, fingerprint, requestId, promise: null };
    let pending;
    try {
      pending = this.fetchGroupedRows(params, offset, limit, requestId);
    } catch (error) {
      pending = Promise.reject(error);
    }
    let promise;
    promise = Promise.resolve(pending)
      .then((result) => (entry.generation === this.generation ? result : null))
      .catch((error) => {
        if (entry.generation === this.generation) throw error;
        return null;
      })
      .finally(() => {
        const current = this.inFlight.get(key);
        if (current && current.requestId === requestId) {
          this.inFlight.delete(key);
        }
        this.activeRequests.delete(requestId);
      });
    entry.promise = promise;
    this.inFlight.set(key, entry);
    this.activeRequests.set(requestId, fingerprint);
    return promise;
  }

  cancelAll() {
    this.generation += 1;
    this.inFlight.clear();
    for (const requestId of [...this.activeRequests.keys()]) {
      this._cancelRequest(requestId);
    }
    this.activeRequests.clear();
    this.currentFingerprint = null;
  }

  _cancelFingerprint(fingerprint) {
    if (fingerprint === null) return;
    for (const [requestId, requestFingerprint] of [...this.activeRequests.entries()]) {
      if (requestFingerprint === fingerprint) {
        this._cancelRequest(requestId);
        this.activeRequests.delete(requestId);
      }
    }
    for (const [key, entry] of [...this.inFlight.entries()]) {
      if (entry.fingerprint === fingerprint) {
        this.inFlight.delete(key);
      }
    }
  }

  _cancelRequest(requestId) {
    if (!this.cancelQuery) return;
    try {
      const pending = this.cancelQuery(requestId);
      if (pending && typeof pending.catch === 'function') pending.catch(() => {});
    } catch {
      // Cancellation is best effort; a failed cancel must not break the view.
    }
  }
}

/**
 * Coordinates foreground content queries (file slices, count/sum, file ids and
 * grouped file positions): identical in-flight requests are shared per
 * fingerprint, a new fingerprint cancels requests of the previous one and
 * results from an older generation resolve to null so callers can ignore them.
 */
export class ContentQueryCoordinator {
  /**
   * @param {{
   *   fetchFiles: (params: any, offset: number, limit: number, requestId: string) => Promise<any>,
   *   fetchCount: (params: any, requestId: string) => Promise<any>,
   *   fetchFileIds: (params: any, requestId: string) => Promise<any>,
   *   fetchPosition?: ((params: any, fileId: number, requestId: string) => Promise<any>) | null,
   *   fetchTimeline?: ((params: any, requestId: string) => Promise<any>) | null,
   *   fetchSidebarCount?: ((params: any, requestId: string) => Promise<any>) | null,
   *   fetchFilePosition?: ((params: any, fileId: number, requestId: string) => Promise<any>) | null,
   *   fetchSearchTextFiles?: ((params: any, requestId: string) => Promise<any>) | null,
   *   fetchSearchTextFileIds?: ((params: any, requestId: string) => Promise<any>) | null,
   *   fetchOverview?: ((params: any, requestId: string) => Promise<any>) | null,
   *   cancelQuery?: ((requestId: string) => Promise<any>) | null,
   *   prefix?: string,
   * }} options
   */
  constructor({
    fetchFiles,
    fetchCount,
    fetchFileIds,
    fetchPosition = null,
    fetchTimeline = null,
    fetchSidebarCount = null,
    fetchFilePosition = null,
    fetchSearchTextFiles = null,
    fetchSearchTextFileIds = null,
    fetchOverview = null,
    cancelQuery = null,
    prefix = 'content',
  }) {
    this.fetchFiles = fetchFiles;
    this.fetchCount = fetchCount;
    this.fetchFileIds = fetchFileIds;
    this.fetchPosition = fetchPosition;
    this.fetchTimeline = fetchTimeline;
    this.fetchSidebarCount = fetchSidebarCount;
    this.fetchFilePosition = fetchFilePosition;
    this.fetchSearchTextFiles = fetchSearchTextFiles;
    this.fetchSearchTextFileIds = fetchSearchTextFileIds;
    this.fetchOverview = fetchOverview;
    this.cancelQuery = cancelQuery;
    this.prefix = prefix;
    this.requestSeq = 0;
    this.channels = {
      files: this._createChannel(),
      count: this._createChannel(),
      fileIds: this._createChannel(),
      position: this._createChannel(),
      timeline: this._createChannel(),
      sidebarCount: this._createChannel(),
      filePosition: this._createChannel(),
      searchTextFiles: this._createChannel(),
      searchTextFileIds: this._createChannel(),
      overview: this._createChannel(),
    };
  }

  _createChannel() {
    return { generation: 0, fingerprint: null, inFlight: new Map(), activeRequests: new Map() };
  }

  requestFiles(params, offset, limit) {
    const fingerprint = queryFingerprint(params);
    return this._request('files', fingerprint, `${offset}|${limit}`, (requestId) =>
      this.fetchFiles(params, offset, limit, requestId));
  }

  requestCount(params) {
    const fingerprint = queryFingerprint(params);
    return this._request('count', fingerprint, '', (requestId) => this.fetchCount(params, requestId));
  }

  requestFileIds(params) {
    const fingerprint = queryFingerprint(params);
    return this._request('fileIds', fingerprint, '', (requestId) => this.fetchFileIds(params, requestId));
  }

  requestPosition(params, fileId) {
    const fetchPosition = this.fetchPosition;
    if (!fetchPosition) return Promise.resolve(null);
    const fingerprint = queryFingerprint(params);
    return this._request('position', fingerprint, String(fileId), (requestId) =>
      fetchPosition(params, fileId, requestId));
  }

  requestTimeline(params) {
    const fetchTimeline = this.fetchTimeline;
    if (!fetchTimeline) return Promise.resolve(null);
    const fingerprint = queryFingerprint(params);
    return this._request('timeline', fingerprint, '', (requestId) =>
      fetchTimeline(params, requestId));
  }

  requestSidebarCount(params) {
    const fetchSidebarCount = this.fetchSidebarCount;
    if (!fetchSidebarCount) return Promise.resolve(null);
    const fingerprint = queryFingerprint(params);
    return this._request('sidebarCount', fingerprint, '', (requestId) =>
      fetchSidebarCount(params, requestId));
  }

  requestFilePosition(params, fileId) {
    const fetchFilePosition = this.fetchFilePosition;
    if (!fetchFilePosition) return Promise.resolve(null);
    const fingerprint = queryFingerprint(params);
    return this._request('filePosition', fingerprint, String(fileId), (requestId) =>
      fetchFilePosition(params, fileId, requestId));
  }

  requestSearchTextFiles(params) {
    const fetchSearchTextFiles = this.fetchSearchTextFiles;
    if (!fetchSearchTextFiles) return Promise.resolve(null);
    const fingerprint = queryFingerprint(params);
    return this._request('searchTextFiles', fingerprint, '', (requestId) =>
      fetchSearchTextFiles(params, requestId));
  }

  requestSearchTextFileIds(params) {
    const fetchSearchTextFileIds = this.fetchSearchTextFileIds;
    if (!fetchSearchTextFileIds) return Promise.resolve(null);
    const fingerprint = queryFingerprint(params);
    return this._request('searchTextFileIds', fingerprint, '', (requestId) =>
      fetchSearchTextFileIds(params, requestId));
  }

  requestOverview(params) {
    const fetchOverview = this.fetchOverview;
    if (!fetchOverview) return Promise.resolve(null);
    const fingerprint = queryFingerprint(params);
    return this._request('overview', fingerprint, '', (requestId) =>
      fetchOverview(params, requestId));
  }

  cancelAll() {
    for (const channel of Object.values(this.channels)) {
      channel.generation += 1;
      channel.fingerprint = null;
      channel.inFlight.clear();
      for (const requestId of [...channel.activeRequests.keys()]) {
        this._cancelRequest(requestId);
      }
      channel.activeRequests.clear();
    }
  }

  _request(channelName, fingerprint, qualifier, invoke) {
    const channel = this.channels[channelName];
    const key = qualifier ? `${fingerprint}|${qualifier}` : fingerprint;
    const existing = channel.inFlight.get(key);
    if (existing && existing.generation === channel.generation) {
      return existing.promise;
    }

    if (channel.fingerprint !== fingerprint) {
      const previousFingerprint = channel.fingerprint;
      channel.generation += 1;
      channel.fingerprint = fingerprint;
      this._cancelFingerprint(channel, previousFingerprint);
    }

    const generation = channel.generation;
    const requestId = `${this.prefix}-${channelName}-${++this.requestSeq}`;
    /** @type {{ generation: number, fingerprint: string, requestId: string, promise: Promise<any> | null }} */
    const entry = { generation, fingerprint, requestId, promise: null };
    let pending;
    try {
      pending = invoke(requestId);
    } catch (error) {
      pending = Promise.reject(error);
    }
    const promise = Promise.resolve(pending)
      .then((result) => (entry.generation === channel.generation ? result : null))
      .catch((error) => {
        if (entry.generation === channel.generation) throw error;
        return null;
      })
      .finally(() => {
        const current = channel.inFlight.get(key);
        if (current && current.requestId === requestId) {
          channel.inFlight.delete(key);
        }
        channel.activeRequests.delete(requestId);
      });
    entry.promise = promise;
    channel.inFlight.set(key, entry);
    channel.activeRequests.set(requestId, fingerprint);
    return promise;
  }

  _cancelFingerprint(channel, fingerprint) {
    if (fingerprint === null) return;
    for (const [requestId, requestFingerprint] of [...channel.activeRequests.entries()]) {
      if (requestFingerprint === fingerprint) {
        this._cancelRequest(requestId);
        channel.activeRequests.delete(requestId);
      }
    }
    for (const [key, entry] of [...channel.inFlight.entries()]) {
      if (entry.fingerprint === fingerprint) {
        channel.inFlight.delete(key);
      }
    }
  }

  _cancelRequest(requestId) {
    if (!this.cancelQuery) return;
    try {
      const pending = this.cancelQuery(requestId);
      if (pending && typeof pending.catch === 'function') pending.catch(() => {});
    } catch {
      // Cancellation is best effort; a failed cancel must not break the view.
    }
  }
}

export class CoalescedRefresh {
  constructor(run, { debounceMs = 50 } = {}) {
    this.run = run;
    this.debounceMs = debounceMs;
    this.entries = new Map();
  }

  schedule(key, reason) {
    let entry = this.entries.get(key);
    if (!entry) {
      entry = { timer: null, running: false, queued: false, reason: undefined };
      this.entries.set(key, entry);
    }
    entry.reason = reason;
    if (entry.running) {
      entry.queued = true;
      return;
    }
    entry.queued = true;
    if (entry.timer) clearTimeout(entry.timer);
    entry.timer = setTimeout(() => {
      entry.timer = null;
      void this._runKey(key);
    }, this.debounceMs);
  }

  async _runKey(key) {
    const entry = this.entries.get(key);
    if (!entry || !entry.queued) return;
    entry.queued = false;
    entry.running = true;
    const reason = entry.reason;
    entry.reason = undefined;
    try {
      await this.run(key, reason);
    } catch {
      // Refresh failures are logged by the caller's run implementation.
    } finally {
      entry.running = false;
      if (entry.queued && !entry.timer) {
        entry.timer = setTimeout(() => {
          entry.timer = null;
          void this._runKey(key);
        }, 0);
      }
    }
  }

  async flush(key) {
    if (key !== undefined) {
      const entry = this.entries.get(key);
      if (!entry) return;
      if (entry.timer) {
        clearTimeout(entry.timer);
        entry.timer = null;
      }
      await this._runKey(key);
      while (entry.queued) {
        if (entry.timer) {
          clearTimeout(entry.timer);
          entry.timer = null;
        }
        await this._runKey(key);
      }
      return;
    }
    await Promise.all([...this.entries.keys()].map((entryKey) => this.flush(entryKey)));
  }

  cancel(key) {
    if (key !== undefined) {
      const entry = this.entries.get(key);
      if (!entry) return;
      if (entry.timer) clearTimeout(entry.timer);
      entry.timer = null;
      entry.queued = false;
      this.entries.delete(key);
      return;
    }
    for (const entry of this.entries.values()) {
      if (entry.timer) clearTimeout(entry.timer);
      entry.timer = null;
      entry.queued = false;
    }
    this.entries.clear();
  }
}

/**
 * Event-driven content refresh coalescer: bursts of catalog/scan/thumbnail
 * events collapse into a single refresh per view key with a 125 ms debounce.
 */
export class CoalescedUpdater extends CoalescedRefresh {
  constructor(run, { debounceMs = 125 } = {}) {
    super(run, { debounceMs });
  }
}
