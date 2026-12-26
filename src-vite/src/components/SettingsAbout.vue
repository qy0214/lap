<template>
  <div class="flex flex-col items-start justify-start gap-4 h-full text-base-content/70 cursor-default">

    <!-- logo -->
    <div class="px-2 flex w-full flex-row items-center justify-start gap-4">
      <div class="shrink-0">
        <img :src="iconLogo" class="w-20 h-20 select-none [-webkit-app-region:no-drag]" draggable="false" />
      </div>
      <div class="flex flex-col text-left">
        <h3 class="text-xl">{{ packageInfo.name }}</h3>
        <p class="mt-2 ui-section-label">{{ $t('settings.about.package.app_description') }}</p>
      </div>
    </div>

    <!-- package info -->
    <div class="w-full px-2">
      <div class="space-y-3 py-4 text-left border-t border-base-content/10 ">
        <div class="grid grid-cols-[84px_1fr] items-start gap-3 text-sm">
          <div>{{ $t('settings.about.package.version') }}</div>
          <div>{{ displayVersion }}</div>
        </div>

        <div class="grid grid-cols-[84px_1fr] items-start gap-3 text-sm">
          <div>{{ $t('settings.about.package.build_time') }}</div>
          <div>{{ buildTime }}</div>
        </div>

        <div class="grid grid-cols-[84px_1fr] items-start gap-3 text-sm">
          <div>{{ $t('settings.about.package.license') }}</div>
          <div>{{ packageInfo.license }}</div>
        </div>

        <div class="grid grid-cols-[84px_1fr] items-center gap-1 text-sm">
          <div>{{ $t('settings.about.package.link') }}</div>
          <div class="flex flex-wrap items-center justify-start">
            <!-- <a
              :href="packageInfo.homepage"
              target="_blank"
              class="inline-flex items-center gap-1.5 rounded-box px-2 py-1 text-xs transition-colors hover:bg-base-100/50 hover:text-primary"
            >
              <IconLink class="t-icon-size-sm" />
              <span>{{ $t('settings.about.package.website') }}</span>
            </a> -->
            <a
              :href="packageInfo.repository"
              target="_blank"
              class="inline-flex items-center gap-1.5 rounded-box px-2 py-1 text-sm transition-colors hover:bg-base-100/50 hover:text-primary"
            >
              <IconGithub class="t-icon-size-sm" />
              <span>{{ $t('settings.about.package.github') }}</span>
            </a>
            <a
              :href="issuesUrl"
              target="_blank"
              class="inline-flex items-center gap-1.5 rounded-box px-2 py-1 text-sm transition-colors hover:bg-base-100/50 hover:text-primary"
            >
              <IconFocus class="t-icon-size-sm" />
              <span>{{ $t('settings.about.package.feedback') }}</span>
            </a>
            <a
              :href="privacyUrl"
              target="_blank"
              class="inline-flex items-center gap-1.5 rounded-box px-2 py-1 text-sm transition-colors hover:bg-base-100/50 hover:text-primary"
            >
              <IconLock class="t-icon-size-sm" />
              <span>{{ $t('settings.about.package.privacy') }}</span>
            </a>
          </div>
        </div>
        <div class="grid grid-cols-[84px_1fr] items-center gap-1 text-sm">
          <div>{{ $t('settings.about.package.sponsor') }}</div>
          <div class="flex items-center justify-start">
            <a
              href="https://ko-fi.com/julyx10"
              target="_blank"
              rel="noopener noreferrer"
              class="inline-flex items-center gap-1.5 rounded-box px-2 py-1 text-sm transition-colors hover:bg-base-100/50 hover:text-primary"
            >
              <IconHeart class="t-icon-size-sm" />
              <span>{{ $t('settings.about.package.sponsor_action') }}</span>
            </a>
          </div>
        </div>
      </div>
    </div>

    <!-- updates -->
    <div class="w-full ui-section">
      <div class="ui-section-header">
        <span >{{ $t('settings.about.section_updates') }}</span>
      </div>
      <div class="ui-section-row gap-4">
        <div class="min-w-0 flex-1 flex flex-col gap-0.5 text-sm leading-5">
          <div>{{ updateStatusText }}</div>
          <div class="text-xs" :class="updateChannel === 'upstream' ? 'text-warning' : 'opacity-70'">{{ updateChannelHint }}</div>
          <progress
            v-if="isDownloadingUpdate"
            class="progress progress-primary mt-1 h-1.5 w-full"
            :value="downloadPercent === null ? undefined : downloadPercent"
            max="100"
          ></progress>
        </div>
        <button
          v-if="updateChannel === 'experiment' && !updateAvailable"
          class="btn btn-sm btn-ghost rounded-box bg-base-100 border border-base-content/30 text-base-content/70 hover:text-base-content shrink-0"
          @click="openReleasesPage"
        >
          {{ $t('settings.about.auto_update.open_releases') }}
        </button>
        <button
          class="btn btn-sm btn-ghost rounded-box bg-base-100 border border-base-content/30 text-base-content/70 hover:text-base-content shrink-0"
          :disabled="isCheckingUpdate || isInstallingUpdate || isDownloadingUpdate"
          @click="handleUpdateAction"
        >
          <span v-if="isCheckingUpdate || isInstallingUpdate || isDownloadingUpdate" class="loading loading-spinner loading-xs"></span>
          <span v-else>{{ updateButtonText }}</span>
        </button>
      </div>
      <div class="ui-section-row gap-4">
        <div class="flex flex-col gap-0.5 text-sm leading-5">
          <div>{{ $t('settings.general.auto_check_updates') }}</div>
        </div>
        <input type="checkbox" class="toggle toggle-primary toggle-sm" v-model="config.settings.autoCheckUpdates" />
      </div>
      <div class="ui-section-row gap-4">
        <div class="flex flex-col gap-0.5 text-sm leading-5">
          <div>{{ $t('settings.about.auto_update.channel_label') }}</div>
          <div class="text-xs opacity-70">{{ $t('settings.about.auto_update.channel_hint') }}</div>
        </div>
        <select v-model="config.settings.updateChannel" class="select select-bordered select-sm w-auto min-w-40 shrink-0">
          <option value="experiment">{{ $t('settings.about.auto_update.channel_experiment') }}</option>
          <option value="upstream">{{ $t('settings.about.auto_update.channel_upstream') }}</option>
        </select>
      </div>
    </div>
    <!-- privacy: anonymous usage statistics (single one-shot event, user opt-out) -->
    <div class="w-full ui-section">
      <div class="ui-section-header">
        <span>{{ $t('settings.about.section_privacy') }}</span>
      </div>
      <div class="ui-section-row gap-4">
        <div class="flex flex-col gap-0.5 text-sm leading-5">
          <div>{{ $t('settings.about.analytics.title') }}</div>
          <div class="text-xs opacity-70">{{ $t('settings.about.analytics.hint') }}</div>
        </div>
        <input
          id="analytics-toggle"
          type="checkbox"
          class="toggle toggle-primary toggle-sm shrink-0"
          :checked="analyticsEnabled"
          :disabled="analyticsBusy"
          @change="handleAnalyticsToggle"
        />
      </div>
    </div>
  </div>
</template>

<script setup lang="ts">
import { computed, ref, onMounted } from 'vue';
import { useI18n } from 'vue-i18n';
import { getPackageInfo, getBuildTime, getAnalyticsEnabled, setAnalyticsEnabled } from '@/common/api';
import { useAppUpdater, MANUAL_RELEASES_URL } from '@/common/updater';
import { openExternalUrl } from '@/common/api';
import { config } from '@/common/config';
import { IconGithub, IconLink, IconLock, IconFocus, IconHeart } from '@/common/icons';
import iconLogo from '@/assets/images/icon.png';

const packageInfo = ref<any>({
  name: '',
  description: '',
  version: '',
  commit_hash: '',
  license: '',
  authors: [],
  homepage: '',
  repository: ''
});
const buildTime = ref('');
const displayVersion = computed(() => {
  const version = packageInfo.value.version || '';
  const commitHash = packageInfo.value.commit_hash || packageInfo.value.commitHash || '';
  return commitHash ? `${version} (${commitHash})` : version;
});
const privacyUrl = computed(() => {
  const repo = packageInfo.value.repository || '';
  if (!repo) return 'https://github.com/julyx10/lap/blob/main/PRIVACY.md';
  return repo.endsWith('/') ? `${repo}blob/main/PRIVACY.md` : `${repo}/blob/main/PRIVACY.md`;
});
const issuesUrl = computed(() => {
  const repo = packageInfo.value.repository || '';
  if (!repo) return 'https://github.com/julyx10/lap/issues';
  return repo.endsWith('/') ? `${repo}issues` : `${repo}/issues`;
});
const { locale, messages } = useI18n();
const localeMsg = computed(() => messages.value[locale.value] as any);
const {
  channel: updateChannel,
  isCheckingUpdate,
  isInstallingUpdate,
  isDownloadingUpdate,
  isUpdateReadyToRestart,
  updateAvailable,
  updateVersion,
  downloadProgressLabel,
  downloadPercent,
  checkError,
  updateButtonText,
  handleUpdateAction,
} = useAppUpdater(localeMsg, {
  toastPlacement: 'center',
  silent: true,
  channel: computed(() => (config.settings.updateChannel || 'experiment') as 'experiment' | 'upstream'),
});

// The manual channel never installs anything, so the Releases page must stay
// reachable even when the version check says we are current.
function openReleasesPage() {
  void openExternalUrl(MANUAL_RELEASES_URL);
}

// Which mechanism the selected channel uses, spelled out under the status line.
const updateChannelHint = computed(() => {
  const au = localeMsg.value.settings.about.auto_update;
  return updateChannel.value === 'upstream' ? au.channel_hint_upstream : au.channel_hint_experiment;
});

// Status line for the Updates section: reflects the current update state.
const updateStatusText = computed(() => {
  const au = localeMsg.value.settings.about.auto_update;
  if (isDownloadingUpdate.value) return downloadProgressLabel.value;
  if (isInstallingUpdate.value) return au.installing;
  if (isCheckingUpdate.value) return au.checking;
  if (checkError.value) return checkError.value;
  if (isUpdateReadyToRestart.value) return au.update_installed_waiting_restart;
  if (updateAvailable.value && updateVersion.value) {
    return au.new_version_available.replace('{version}', updateVersion.value);
  }
  return au.latest_version;
});

onMounted(async () => {
  try {
    // Defensive: a null answer must not blank the whole About tab.
    packageInfo.value = (await getPackageInfo()) || packageInfo.value;
    const time = await getBuildTime();
    buildTime.value = time || '';
  } catch (error) {
    console.error('Failed to load about info:', error);
  }
  try {
    analyticsEnabled.value = await getAnalyticsEnabled();
  } catch (error) {
    console.error('Failed to load analytics preference:', error);
  }
});

// Anonymous usage statistics opt-out. The backend only ever sends one
// nameless `app_started` event; this just gates whether it is sent at all.
const analyticsEnabled = ref(true);
const analyticsBusy = ref(false);

async function handleAnalyticsToggle(event) {
  const next = !!event?.target?.checked;
  analyticsBusy.value = true;
  try {
    const applied = await setAnalyticsEnabled(next);
    analyticsEnabled.value = applied;
    if (event?.target) event.target.checked = applied;
  } catch (error) {
    console.error('Failed to store analytics preference:', error);
    if (event?.target) event.target.checked = analyticsEnabled.value;
  } finally {
    analyticsBusy.value = false;
  }
}
</script>
