import { computed, ref, watch, type Ref } from 'vue';
import { check, type Update, type DownloadEvent } from '@tauri-apps/plugin-updater';
import { relaunch } from '@tauri-apps/plugin-process';
import { getVersion } from '@tauri-apps/api/app';
import { openExternalUrl } from '@/common/api';
import { useToast, type ToastPlacement } from '@/common/toast';

const UPDATE_CHECK_INTERVAL = 24 * 60 * 60 * 1000;
const UPDATE_CHECK_KEY = 'lap_last_update_check';
const UPDATE_RELEASE_NOTE_KEY = 'lap_update_release_note_version';
const UPDATE_CHECK_TIMEOUT_MS = 8_000;

/**
 * Two update channels:
 *
 * - `experiment` (default): this fork's own builds. They are not signed for the
 *   Tauri updater, so the check compares the newest release tag in this fork's
 *   GitHub repository against the running version and the action opens the
 *   Releases page for a manual download (MSI or portable zip).
 * - `upstream`: upstream julyx10/lap's official release feed. Only upstream
 *   signs artifacts with the configured updater key, so this channel is the one
 *   that can download and install in place.
 */
export type UpdateChannel = 'experiment' | 'upstream';

export const EXPERIMENT_REPO = 'qy0214/lap';
export const MANUAL_RELEASES_URL = `https://github.com/${EXPERIMENT_REPO}/releases`;
const EXPERIMENT_RELEASES_API = `https://api.github.com/repos/${EXPERIMENT_REPO}/releases?per_page=20`;

function extractRawErrorMessage(error: unknown) {
  if (typeof error === 'string') return error.trim();
  if (error && typeof error === 'object' && 'message' in error && typeof (error as any).message === 'string') {
    return (error as any).message.trim();
  }
  return '';
}

function isSensitiveNetworkError(message: string) {
  const normalizedMessage = message.toLowerCase();
  return (
    normalizedMessage.includes('error sending request') ||
    normalizedMessage.includes('failed to send request') ||
    normalizedMessage.includes('failed to download') ||
    normalizedMessage.includes('timed out') ||
    normalizedMessage.includes('dns') ||
    normalizedMessage.includes('getaddrinfo') ||
    normalizedMessage.includes('connection refused') ||
    normalizedMessage.includes('connection reset') ||
    normalizedMessage.includes('network') ||
    normalizedMessage.includes('http://') ||
    normalizedMessage.includes('https://') ||
    normalizedMessage.includes('url')
  );
}

function getErrorMessage(error: unknown, fallback: string) {
  const message = extractRawErrorMessage(error);
  if (!message || isSensitiveNetworkError(message)) {
    return fallback;
  }
  return message;
}

interface AppUpdaterOptions {
  toastPlacement?: ToastPlacement;
  silent?: boolean; // suppress check-result toasts; the caller surfaces the state inline instead
  channel?: Ref<UpdateChannel>;
}

/** Numeric semver comparison: is `candidate` newer than `current`? */
function isNewerVersion(candidate: string, current: string) {
  const parse = (value: string) =>
    value
      .trim()
      .replace(/^v/i, '')
      .split(/[.+-]/)
      .map(part => Number.parseInt(part, 10) || 0);
  const left = parse(candidate);
  const right = parse(current);
  const length = Math.max(left.length, right.length);
  for (let index = 0; index < length; index += 1) {
    const a = left[index] ?? 0;
    const b = right[index] ?? 0;
    if (a > b) return true;
    if (a < b) return false;
  }
  return false;
}

/** Newest non-draft release of this fork, or null when the repo has none yet. */
async function fetchLatestExperimentRelease(): Promise<{ version: string } | null> {
  const response = await fetch(EXPERIMENT_RELEASES_API, {
    headers: { Accept: 'application/vnd.github+json' },
  });
  if (!response.ok) {
    throw new Error(`GitHub releases request failed with HTTP ${response.status}`);
  }
  const releases = (await response.json()) as Array<{
    tag_name?: string;
    draft?: boolean;
  }>;
  const versions = releases
    .filter(release => !release.draft && release.tag_name)
    .map(release => release.tag_name as string);
  if (!versions.length) return null;
  return versions.reduce((best, version) => (isNewerVersion(version, best) ? version : best));
}

export function useAppUpdater(localeMsg: Ref<any>, options: AppUpdaterOptions = {}) {
  const toast = useToast();
  const toastPlacement = options.toastPlacement ?? 'bottom-right';
  const silent = options.silent ?? false;
  const channel = options.channel ?? ref<UpdateChannel>('experiment');
  const updateAvailable = ref(false);
  const isCheckingUpdate = ref(false);
  const isInstallingUpdate = ref(false);
  const isDownloadingUpdate = ref(false);
  const isUpdateReadyToRestart = ref(false);
  const isReleaseNoteVisible = ref(false);
  const updateVersion = ref('');
  const downloadPercent = ref<number | null>(null);
  const checkError = ref('');
  let downloadTotalBytes = 0;
  let downloadedBytes = 0;
  let currentUpdate: Update | null = null;

  const restartLabel = computed(() => localeMsg.value.settings.about.auto_update.restart);
  const releaseNoteLabel = computed(() => localeMsg.value.settings.about.auto_update.release_note);
  const releaseNoteVersion = computed(() => {
    return isReleaseNoteVisible.value ? localStorage.getItem(UPDATE_RELEASE_NOTE_KEY) || '' : '';
  });
  const releaseNoteUrl = computed(() => {
    if (!releaseNoteVersion.value) return '';
    return `${MANUAL_RELEASES_URL}/tag/v${releaseNoteVersion.value}`;
  });
  const downloadProgressLabel = computed(() => {
    if (downloadPercent.value === null) {
      return localeMsg.value.settings.about.auto_update.downloading_update;
    }
    return localeMsg.value.settings.about.auto_update.downloading.replace(
      '{percent}',
      String(downloadPercent.value)
    );
  });

  const updateButtonTooltip = computed(() => {
    if (isDownloadingUpdate.value) {
      return downloadProgressLabel.value;
    }
    if (isInstallingUpdate.value) {
      return localeMsg.value.settings.about.auto_update.installing;
    }
    if (isCheckingUpdate.value) {
      return localeMsg.value.settings.about.auto_update.checking;
    }
    if (isUpdateReadyToRestart.value) {
      return restartLabel.value;
    }
    if (isReleaseNoteVisible.value) {
      return releaseNoteLabel.value;
    }
    if (updateAvailable.value && updateVersion.value) {
      return localeMsg.value.settings.about.auto_update.new_version_available.replace('{version}', updateVersion.value);
    }
    return localeMsg.value.settings.about.auto_update.check;
  });

  const updateButtonText = computed(() => {
    if (channel.value === 'experiment') {
      if (isCheckingUpdate.value) return localeMsg.value.settings.about.auto_update.checking;
      if (updateAvailable.value) return localeMsg.value.settings.about.auto_update.manual_download;
      return localeMsg.value.settings.about.auto_update.check;
    }
    if (isDownloadingUpdate.value) return downloadProgressLabel.value;
    if (isInstallingUpdate.value) return localeMsg.value.settings.about.auto_update.installing;
    if (isCheckingUpdate.value) return localeMsg.value.settings.about.auto_update.checking;
    if (isUpdateReadyToRestart.value) return restartLabel.value;
    if (isReleaseNoteVisible.value) return releaseNoteLabel.value;
    if (updateAvailable.value) return localeMsg.value.settings.about.auto_update.update;
    return localeMsg.value.settings.about.auto_update.check;
  });

  const isUpdateActionEnabled = computed(
    () => channel.value === 'experiment' || updateAvailable.value || isUpdateReadyToRestart.value || isReleaseNoteVisible.value
  );

  function resetDownloadProgress() {
    isDownloadingUpdate.value = false;
    downloadPercent.value = null;
    downloadTotalBytes = 0;
    downloadedBytes = 0;
  }

  // Switching channels must not keep the other channel's idea of "newest":
  // the upstream feed reports 0.4.1 while this fork is still on 0.0.x, and that
  // mismatch showed up as a bogus update on the experiment channel.
  watch(
    channel,
    () => {
      resetPendingUpdateState();
      checkError.value = '';
      void checkForUpdates(false);
    },
    { flush: 'post' }
  );

  function resetPendingUpdateState() {
    updateAvailable.value = false;
    updateVersion.value = '';
    currentUpdate = null;
  }

  function markUpdateReadyToRestart() {
    localStorage.setItem(UPDATE_RELEASE_NOTE_KEY, updateVersion.value);
    resetPendingUpdateState();
    isUpdateReadyToRestart.value = true;
  }

  function loadReleaseNoteState() {
    isReleaseNoteVisible.value = !!localStorage.getItem(UPDATE_RELEASE_NOTE_KEY);
  }

  async function checkWithTimeout() {
    let timeoutId: number | null = null;
    try {
      return await Promise.race([
        check(),
        new Promise<never>((_, reject) => {
          timeoutId = window.setTimeout(() => {
            reject(new Error('Update check timed out after 8 seconds'));
          }, UPDATE_CHECK_TIMEOUT_MS);
        }),
      ]);
    } finally {
      if (timeoutId !== null) {
        window.clearTimeout(timeoutId);
      }
    }
  }

  function handleDownloadEvent(event: DownloadEvent) {
    if (event.event === 'Started') {
      isDownloadingUpdate.value = true;
      downloadTotalBytes = event.data.contentLength || 0;
      downloadedBytes = 0;
      downloadPercent.value = downloadTotalBytes > 0 ? 0 : null;
      if (!silent) {
        toast.info(localeMsg.value.settings.about.auto_update.downloading_started, { placement: toastPlacement });
      }
      return;
    }

    if (event.event === 'Progress') {
      downloadedBytes += event.data.chunkLength;
      if (downloadTotalBytes > 0) {
        downloadPercent.value = Math.min(100, Math.round((downloadedBytes / downloadTotalBytes) * 100));
      }
      return;
    }

    if (event.event === 'Finished') {
      isDownloadingUpdate.value = false;
      downloadPercent.value = 100;
      if (!silent) {
        toast.success(localeMsg.value.settings.about.auto_update.download_finished, { placement: toastPlacement });
      }
    }
  }

  async function checkForUpdates(manual = false) {
    if (isCheckingUpdate.value || isInstallingUpdate.value) return;

    if (!manual) {
      const lastCheck = localStorage.getItem(`${UPDATE_CHECK_KEY}_${channel.value}`);
      if (lastCheck && Date.now() - Number(lastCheck) < UPDATE_CHECK_INTERVAL) {
        return;
      }
    }

    isCheckingUpdate.value = true;
    checkError.value = '';
    resetPendingUpdateState();
    resetDownloadProgress();

    try {
      if (channel.value === 'experiment') {
        // Our builds are not signed for the Tauri updater: compare release tags
        // and let the user download the MSI / portable zip manually.
        const currentVersion = await getVersion();
        const latest = await fetchLatestExperimentRelease();
        localStorage.setItem(`${UPDATE_CHECK_KEY}_experiment`, String(Date.now()));
        const newer = latest?.version ?? '';
        if (!newer || !isNewerVersion(newer, currentVersion)) {
          if (manual && !silent) {
            toast.info(localeMsg.value.settings.about.auto_update.latest_version, { placement: toastPlacement });
          }
          return;
        }
        const displayVersion = newer.replace(/^v/i, '');
        updateAvailable.value = true;
        updateVersion.value = displayVersion;
        if (!silent) {
          toast.info(
            localeMsg.value.settings.about.auto_update.new_version_available.replace('{version}', displayVersion),
            { placement: toastPlacement }
          );
        }
        return;
      }

      const update = await checkWithTimeout();
      localStorage.setItem(`${UPDATE_CHECK_KEY}_upstream`, String(Date.now()));
      if (!update) {
        if (manual && !silent) {
          toast.info(localeMsg.value.settings.about.auto_update.latest_version, { placement: toastPlacement });
        }
        return;
      }

      updateAvailable.value = true;
      updateVersion.value = update.version;
      currentUpdate = update;
      if (!silent) {
        toast.info(
          localeMsg.value.settings.about.auto_update.new_version_available.replace('{version}', update.version),
          { placement: toastPlacement }
        );
      }
    } catch (error: unknown) {
      const rawMessage = extractRawErrorMessage(error);
      const platformUnavailable = /None of the fallback platforms .* were found in the response `platforms` object/i.test(rawMessage)
        || /the platform `[^`]+` was not found in the response `platforms` object/i.test(rawMessage);
      const message = platformUnavailable
        ? localeMsg.value.settings.about.auto_update.platform_unavailable
        : getErrorMessage(error, localeMsg.value.settings.about.auto_update.failed_check);
      console.error('Failed to check for updates:', error);
      checkError.value = message;
      if (manual && !silent) {
        toast.error(message, { placement: toastPlacement });
      }
    } finally {
      isCheckingUpdate.value = false;
    }
  }

  async function installAvailableUpdate() {
    if (isInstallingUpdate.value) return;

    if (isUpdateReadyToRestart.value) {
      try {
        await relaunch();
      } catch (error: unknown) {
        const message = getErrorMessage(error, localeMsg.value.settings.about.auto_update.failed_install);
        console.error('Failed to relaunch after update:', error);
        toast.error(message, { placement: toastPlacement });
      }
      return;
    }

    if (!currentUpdate) return;

    try {
      isInstallingUpdate.value = true;
      resetDownloadProgress();
      if (!silent) {
        toast.info(localeMsg.value.settings.about.auto_update.downloading_update, { placement: toastPlacement });
      }
      await currentUpdate.downloadAndInstall(handleDownloadEvent);
      markUpdateReadyToRestart();
      toast.success(localeMsg.value.settings.about.auto_update.update_installed_waiting_restart, { placement: toastPlacement });
    } catch (error: unknown) {
      resetDownloadProgress();
      const message = getErrorMessage(error, localeMsg.value.settings.about.auto_update.failed_install);
      console.error('Failed to install update:', error);
      toast.error(message, { placement: toastPlacement });
    } finally {
      resetDownloadProgress();
      isInstallingUpdate.value = false;
    }
  }

  async function handleUpdateAction() {
    if (channel.value === 'experiment') {
      // Manual channel: never installs anything itself, it opens the releases page.
      if (updateAvailable.value) {
        await openExternalUrl(`${MANUAL_RELEASES_URL}/tag/v${updateVersion.value}`);
        return;
      }
      await checkForUpdates(true);
      return;
    }
    if (isInstallingUpdate.value || isCheckingUpdate.value) return;
    if (updateAvailable.value || isUpdateReadyToRestart.value) {
      await installAvailableUpdate();
      return;
    }
    if (isReleaseNoteVisible.value && releaseNoteUrl.value) {
      await openExternalUrl(releaseNoteUrl.value);
      localStorage.removeItem(UPDATE_RELEASE_NOTE_KEY);
      isReleaseNoteVisible.value = false;
      return;
    }
    await checkForUpdates(true);
  }

  loadReleaseNoteState();

  return {
    channel,
    updateAvailable,
    isCheckingUpdate,
    isInstallingUpdate,
    isUpdateReadyToRestart,
    isReleaseNoteVisible,
    updateVersion,
    isDownloadingUpdate,
    downloadPercent,
    checkError,
    updateButtonTooltip,
    updateButtonText,
    downloadProgressLabel,
    isUpdateActionEnabled,
    checkForUpdates,
    installAvailableUpdate,
    handleUpdateAction,
  };
}
