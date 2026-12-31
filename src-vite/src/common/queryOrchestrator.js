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
