<template>
  <div class="sidebar-panel relative overflow-hidden">
    <!-- Face Indexing Progress Overlay -->
    <div v-if="isIndexing" 
      class="absolute inset-0 z-50 bg-base-200/80 backdrop-blur-md"
    >
      <div class="mt-8 px-2 flex flex-col items-center text-base-content/50">
        <IconUpdate class="w-8 h-8 mb-2 animate-spin" />
        <span class="text-sm text-center">
          {{ indexProgress.phase === 'clustering' 
            ? $t('face_index.clustering') 
            : $t('face_index.indexing', { current: indexProgress.current.toLocaleString(), total: indexProgress.total.toLocaleString() }) 
          }}
        </span>
        <span v-if="indexProgress.phase === 'clustering' && clusterProgressText" class="text-xs text-center mt-1">
          {{ clusterProgressText }}
        </span>
        <span v-else-if="indexProgress.faces_found > 0" class="text-xs text-center mt-1">
          {{ $t('face_index.faces_found', { count: indexProgress.faces_found.toLocaleString() }) }}
        </span>
        <span v-if="indexingThroughput" class="text-xs text-center mt-1 opacity-70">
          {{ indexingThroughput }}
        </span>
        <button class="btn btn-primary btn-sm mt-4" @click="clickCancelIndex">
          <IconClose class="w-4 h-4" />
          {{ $t('face_index.cancel') }}
        </button>
      </div>
    </div>

    <!-- Incomplete Indexing Warning Banner -->
    <div v-if="allPersons.length > 0 && incompleteCount > 0 && !isIndexing" class="flex-none px-2 py-2">
        <div class="p-3 rounded-box flex flex-row items-center gap-2">
          <IconUpdate class="w-5 h-5 shrink-0" />
          <span class="text-xs flex-1">
            {{ $t('face_index.incomplete', { count: incompleteCount.toLocaleString() }) }}
          </span>
          <button class="btn btn-xs btn-primary" @click="() => clickIndexFaces()">
            {{ $t('face_index.resume') }}
          </button>
        </div>
    </div>

    <PanelHeader :title="titlebar" :count="allPersonCount">
      <template #badge>
        <span class="px-1.5 h-5 inline-flex items-center rounded-box text-xs font-medium tracking-[0.08em] text-warning border border-warning/30 bg-warning/10 cursor-default shrink-0">
          BETA
        </span>
      </template>
      <template #actions>
        <SortMenuButton v-model="config.settings.personSort" kind="category" />
        <ContextMenu :menuItems="personPanelMenuItems" :iconMenu="IconMore" :smallIcon="true" />
      </template>
    </PanelHeader>

    <div class="mx-1 mb-2 px-1 shrink-0">
      <SearchInput v-model="personSearch" :placeholder="$t('menu.person.search')" :disabled="personSearchDisabled" />
    </div>

    <!-- Unassigned (pending) faces view -->
    <div v-if="showUnassigned" class="grow flex flex-col overflow-hidden">
      <div class="flex items-center gap-2 px-3 py-2 shrink-0">
        <button class="btn btn-xs btn-ghost" @click="closeUnassigned">
          ← {{ $t('menu.person.back_to_people') }}
        </button>
        <span class="text-xs text-base-content/50">
          {{ unassignedCount.toLocaleString() }} {{ $t('menu.person.unassigned') }}
        </span>
        <div v-if="selectedFaceIds.size" class="ml-auto flex items-center gap-2">
          <select
            class="select select-xs"
            :value="assignTargetId ?? ''"
            @change="assignTargetId = Number(($event.target as HTMLSelectElement).value) || null"
          >
            <option value="">{{ $t('menu.person.assign_pick') }}</option>
            <option v-for="person in allPersons" :key="person.id" :value="person.id">
              {{ getPersonDisplayName(person) }}
            </option>
          </select>
          <input
            v-model="assignNewName"
            type="text"
            class="input input-xs w-32"
            :placeholder="$t('menu.person.assign_new')"
          />
          <button
            class="btn btn-xs btn-primary"
            :disabled="unassignedLoading"
            @click="assignSelected(assignTargetId, assignNewName)"
          >
            {{ $t('menu.person.assign_do') }}
          </button>
        </div>
      </div>
      <div class="grow overflow-y-auto px-2 pb-2">
        <div class="grid grid-cols-3 gap-1">
          <button
            v-for="face in unassignedFaces"
            :key="face.face_id"
            :class="[
              'relative aspect-square rounded overflow-hidden bg-base-300/40',
              selectedFaceIds.has(face.face_id) ? 'ring-2 ring-primary' : '',
            ]"
            @click="toggleFaceSelected(face.face_id)"
          >
            <img
              :src="getThumbUrl(face.file_id)"
              class="w-full h-full object-cover"
              loading="lazy"
            />
            <span
              v-if="selectedFaceIds.has(face.face_id)"
              class="absolute top-1 right-1 w-4 h-4 rounded-full bg-primary text-primary-content text-[10px] flex items-center justify-center"
            >✓</span>
          </button>
        </div>
        <div v-if="unassignedFaces.length === 0 && !unassignedLoading" class="text-center text-base-content/40 text-sm py-8">
          {{ $t('menu.person.unassigned_empty') }}
        </div>
        <div v-if="unassignedHasMore" class="text-center py-2">
          <button class="btn btn-xs btn-ghost" :disabled="unassignedLoading" @click="loadUnassignedPage(unassignedPage + 1)">
            {{ $t('menu.person.load_more') }}
          </button>
        </div>
      </div>
    </div>

    <!-- Person List -->
    <div
      v-else-if="allPersons.length > 0"
      class="grow overflow-x-hidden overflow-y-auto"
      @scroll="handlePersonListScroll"
    >
      <ul>
        <li v-for="person in sortedPersons" :key="person.id" :id="'person-' + person.id">
          <div
            :class="[
              'sidebar-item gap-2 group',
              selectedPerson && selectedPerson.id === person.id && !isRenamingPerson ? 'sidebar-item-selected' : 'sidebar-item-hover',
            ]"
            @click="selectPerson(person)"
            @contextmenu.prevent.stop="(e: MouseEvent) => handlePersonContextMenu(person, e)"
          >
            <!-- Face thumbnail -->
            <div class="w-8 h-8 rounded-full overflow-hidden bg-base-300/70 ring-1 ring-base-content/5 shrink-0 flex items-center justify-center">
              <img 
                v-if="person.thumbnail" 
                :src="'data:image/jpeg;base64,' + person.thumbnail" 
                class="w-full h-full object-cover"
              />
              <IconPerson v-else class="w-5 h-5 text-base-content/30" />
            </div>
            
            <!-- Name input or display -->
            <input v-if="selectedPerson && selectedPerson.id === person.id && isRenamingPerson"
              ref="personInputRef"
              type="text"
              maxlength="255"
              class="input px-1 flex-1 focus:border text-base"
              v-model="person.name"
              @keydown.enter="handleRenamePerson"
              @keydown.esc="cancelRenamePerson"
              @blur="handleRenamePerson"
            />
            <template v-else>
              <span class="sidebar-item-label" @dblclick.stop="startRenamePerson(person)">
                {{ getPersonDisplayName(person) }}
              </span>
              <!-- Confirmation marker and action on a sidebar person item -->
              <button
                v-if="!person.reviewed_at"
                type="button"
                class="btn btn-xs btn-ghost shrink-0"
                :disabled="confirmBusy === person.id"
                :title="$t('menu.person.confirm_cluster')"
                @click.stop="confirmPersonNow(person)"
              >
                <IconUnChecked class="w-3.5 h-3.5" />
              </button>
              <span
                v-else
                class="shrink-0 text-primary"
                :title="$t('menu.person.cluster_confirmed')"
              >
                <IconChecked class="w-3.5 h-3.5" />
              </span>
              <div class="ml-auto flex flex-row items-center text-base-content/30">
                <span v-if="person.count" class="sidebar-item-count shrink-0">
                  {{ person.count.toLocaleString() }}
                </span>
                <div :class="[
                    selectedPerson?.id === person.id ? '' : 'hidden group-hover:flex'
                  ]"
                >
                  <ContextMenu
                    :ref="(el: any) => { if (el) personContextMenus[person.id] = el }"
                    :iconMenu="IconMore"
                    :menuItems="getMoreMenuItems()"
                    :smallIcon="true"
                  />
                </div>
              </div>
            </template>
          </div>
        </li>
      </ul>
    </div>

    <div v-else-if="isLoadingPersons" class="sidebar-empty text-sm">
      <span class="text-center">{{ $t('tooltip.loading') }}</span>
    </div>

    <div v-else-if="personSearch" class="sidebar-empty text-sm">
      <span class="text-center">{{ $t('tooltip.not_found.person') }}</span>
    </div>

    <!-- No Persons Found Message -->
    <div v-else-if="!isIndexing && incompleteCount > 0" class="sidebar-empty">
      <span class="text-sm text-center">{{ $t('face_index.incomplete', { count: incompleteCount.toLocaleString() }) }}</span>
      <button class="btn btn-primary btn-sm mt-4 rounded-box" @click="() => clickIndexFaces()">
        <IconUpdate class="w-4 h-4" />
        {{ $t('face_index.resume') }}
      </button>
    </div>

    <div v-else-if="!isIndexing" class="sidebar-empty text-sm">
      <span class="text-center">{{ $t('tooltip.not_found.person') }}</span>
    </div>

  </div>

  <!-- Merge person dialog -->
  <ModalDialog
    v-if="showMergeDialog"
    class="w-100"
    :title="$t('merge_person.title', { person: mergeSource ? getPersonDisplayName(mergeSource) : '' })"
    @cancel="closeMergeDialog"
  >
    <div class="flex flex-col gap-2 min-h-0">
      <div class="text-xs text-base-content/60">{{ $t('merge_person.description') }}</div>
      <SearchInput v-model="mergeSearch" :placeholder="$t('merge_person.search')" />
      <div class="max-h-72 overflow-y-auto">
        <div v-if="mergeLoading" class="text-center text-xs text-base-content/50 py-4">
          {{ $t('tooltip.loading') }}
        </div>
        <div v-else-if="mergeCandidates.length === 0" class="text-center text-xs text-base-content/50 py-4">
          {{ $t('merge_person.empty') }}
        </div>
        <button
          v-for="candidate in mergeCandidates"
          :key="candidate.id"
          type="button"
          class="w-full flex items-center gap-2 px-2 h-10 rounded-box text-left hover:bg-base-200"
          :class="mergeTarget && mergeTarget.id === candidate.id ? 'bg-base-200 ring-1 ring-primary' : ''"
          @click="mergeTarget = candidate"
        >
          <div class="w-8 h-8 rounded-full overflow-hidden bg-base-300/70 shrink-0 flex items-center justify-center">
            <img v-if="candidate.thumbnail" :src="'data:image/jpeg;base64,' + candidate.thumbnail" class="w-full h-full object-cover" />
            <IconPerson v-else class="w-5 h-5 text-base-content/30" />
          </div>
          <span class="flex-1 truncate">{{ getPersonDisplayName(candidate) }}</span>
          <span v-if="candidate.count" class="text-xs text-base-content/50">{{ candidate.count.toLocaleString() }}</span>
        </button>
      </div>
      <div class="flex justify-end gap-2 pt-2">
        <button class="t-button-default" @click="closeMergeDialog">{{ $t('msgbox.cancel') }}</button>
        <button class="t-button-primary" :disabled="!mergeTarget || mergeBusy" @click="confirmMergePersons">
          {{ $t('merge_person.confirm') }}
        </button>
      </div>
    </div>
  </ModalDialog>

  <!-- Face model pack download (license consent before any byte is fetched) -->
  <ModalDialog
    v-if="modelPackPending"
    class="w-100"
    :title="$t('face_model_pack.title')"
    @cancel="closeModelPackDialog"
  >
    <div class="flex flex-col gap-2 min-h-0">
      <div class="text-xs text-base-content/60">{{ $t('face_model_pack.description') }}</div>
      <div class="text-xs text-base-content/60">
        {{ $t('face_model_pack.license') }}
        <a
          href="#"
          class="link link-primary"
          @click.prevent="openExternalUrl(modelPackStatus?.license_url || 'https://github.com/deepinsight/insightface#license')"
        >{{ $t('face_model_pack.license_link') }}</a>
      </div>
      <progress
        v-if="modelPackInstalling"
        class="progress progress-primary w-full h-1.5"
        :value="modelPackPercent ?? undefined"
        max="100"
      ></progress>
      <div v-if="modelPackInstalling" class="text-xs opacity-70">
        {{ modelPackPercent !== null ? $t('face_model_pack.downloading', { percent: modelPackPercent }) : $t('face_model_pack.downloading_unknown') }}
      </div>
      <div v-if="modelPackError" class="text-xs text-error break-all">{{ modelPackError }}</div>
      <div class="flex justify-end gap-2 pt-2">
        <button class="t-button-default" :disabled="modelPackInstalling" @click="closeModelPackDialog">
          {{ $t('face_model_pack.cancel') }}
        </button>
        <button class="t-button-primary" :disabled="modelPackInstalling" @click="confirmModelPackDownload">
          <span v-if="modelPackInstalling" class="loading loading-spinner loading-xs"></span>
          <span v-else>{{ $t('face_model_pack.download') }}</span>
        </button>
      </div>
    </div>
  </ModalDialog>

  <!-- Delete person confirmation -->
  <MessageBox
    v-if="showDeletePersonMsgbox"
    :title="$t('msgbox.delete_person.title')"
    :message="`${$t('msgbox.delete_person.content', { person: getPersonDisplayName(selectedPerson) })}`"
    :OkText="$t('msgbox.delete_person.ok')"
    :cancelText="$t('msgbox.cancel')"
    :warningOk="true"
    @ok="clickDeletePerson"
    @cancel="showDeletePersonMsgbox = false"
  />

  <!-- Reset faces confirmation -->
  <MessageBox
    v-if="showResetFacesMsgbox"
    :title="$t('msgbox.reset_faces.title')"
    :message="$t('msgbox.reset_faces.content')"
    :OkText="$t('msgbox.reset_faces.ok')"
    :cancelText="$t('msgbox.cancel')"
    :warningOk="true"
    @ok="onResetFacesConfirm"
    @cancel="showResetFacesMsgbox = false"
  />
</template>

<script setup lang="ts">
import SearchInput from '@/components/SearchInput.vue';
import PanelHeader from '@/components/PanelHeader.vue';
import { ref, onMounted, onUnmounted, computed, nextTick, watch } from 'vue';
import { useI18n } from 'vue-i18n';
import { config, libConfig } from '@/common/config';
import { getPersonsPage, renamePerson, confirmPerson, deletePerson, mergePersons, indexFaces, cancelFaceIndex, isFaceIndexing, listenFaceIndexProgress, listenFaceIndexFinished, listenClusterProgress, resetFaces, getFaceStats, getUnassignedFacesPage, getUnassignedFaceCount, assignFacesToPerson, undoLastPersonMerge, hasPersonMergeUndo, faceModelPackStatus, faceModelPackInstall, listenFaceModelPackProgress, openExternalUrl } from '@/common/api';
import { getThumbUrl } from '@/common/utils';
import { useToast } from '@/common/toast';
import { useLibraryChangeRefresh } from '@/composables/useLibraryChangeRefresh';
import { usePersonBrowse } from '@/composables/usePersonBrowse';
import { SIDEBAR, PERSON_PAGE_SIZE } from '@/common/constants';
import { 
  IconPerson, 
  IconMore, 
  IconRename, 
  IconRemove,
  IconRestore,
  IconUpdate,
  IconClose,
  IconLink,
  IconChecked,
  IconUnChecked,
} from '@/common/icons';

import ContextMenu from '@/components/ContextMenu.vue';
import MessageBox from '@/components/MessageBox.vue';
import ModalDialog from '@/components/ModalDialog.vue';
import SortMenuButton from '@/components/SortMenuButton.vue';

const props = defineProps({
  titlebar: {
    type: String,
    required: true
  }
});

const emit = defineEmits(['editDataChanged']);

/// i18n
const { locale, messages, t: translate } = useI18n();
const localeMsg = computed(() => messages.value[locale.value] as any);

// The backend returns the reason a merge or an undo failed, so the user has
// to see it instead of watching a click that looks like it did nothing.
const toast = useToast();

// The confirm action on a sidebar person item.
const confirmBusy = ref<number | null>(null);

async function confirmPersonNow(person: any) {
  confirmBusy.value = person.id;
  try {
    await confirmPerson(person.id);
    // The marker lives on the person, so the sidebar list has to reload.
    await loadPersons(true, true);
    toast.success(translate('menu.person.cluster_confirmed'));
  } catch (error) {
    console.error('confirmPerson error:', error);
    toast.error(String(error));
  } finally {
    confirmBusy.value = null;
  }
}

// persons
const allPersons = ref<any[]>([]);

// ---- unassigned (pending) faces view ----
const showUnassigned = ref(false);
const unassignedFaces = ref<any[]>([]);
const unassignedCount = ref(0);
const unassignedLoading = ref(false);
const unassignedPage = ref(0);
const unassignedHasMore = ref(false);
const selectedFaceIds = ref<Set<number>>(new Set());
const assignTargetId = ref<number | null>(null);
const assignNewName = ref('');
const canUndoMerge = ref(false);

async function refreshUnassignedCount() {
  unassignedCount.value = await getUnassignedFaceCount();
}

// The sidebar and the cluster grid share one "is there something to undo"
// state, so it is refreshed from the shared revision - not from the
// unassigned count, which has nothing to do with the merge history.
async function refreshCanUndoMerge() {
  canUndoMerge.value = await hasPersonMergeUndo();
}

async function loadUnassignedPage(page: number) {
  unassignedLoading.value = true;
  try {
    const limit = 24;
    const rows: any[] = (await getUnassignedFacesPage(page * limit, limit)) || [];
    unassignedFaces.value = page === 0 ? rows : [...unassignedFaces.value, ...rows];
    unassignedHasMore.value = rows.length === limit;
    unassignedPage.value = page;
  } finally {
    unassignedLoading.value = false;
  }
}

function openUnassigned() {
  showUnassigned.value = true;
  selectedFaceIds.value = new Set();
  void refreshUnassignedCount().then(() => loadUnassignedPage(0));
}

function closeUnassigned() {
  showUnassigned.value = false;
  selectedFaceIds.value = new Set();
  void refreshUnassignedCount();
}

function toggleFaceSelected(faceId: number) {
  const next = new Set(selectedFaceIds.value);
  if (next.has(faceId)) {
    next.delete(faceId);
  } else {
    next.add(faceId);
  }
  selectedFaceIds.value = next;
}

async function assignSelected(targetId: number | null, newName: string) {
  const ids = [...selectedFaceIds.value];
  if (!ids.length || (targetId == null && !newName.trim())) return;
  unassignedLoading.value = true;
  try {
    await assignFacesToPerson(ids, targetId, newName.trim() || null);
    selectedFaceIds.value = new Set();
    assignNewName.value = '';
    unassignedFaces.value = unassignedFaces.value.filter(
      (face: any) => !ids.includes(face.face_id),
    );
    await refreshUnassignedCount();
    // The faces moved to another person, so the cluster list changed: the
    // sidebar and the grid reload through the revision.
    invalidateClusters();
  } finally {
    unassignedLoading.value = false;
  }
}

async function clickUndoMerge() {
  try {
    const undone = await undoLastPersonMerge();
    if (undone > 0) {
      await refreshUnassignedCount();
      // The undo brought a person back, so the cluster list changed.
      invalidateClusters();
      await refreshCanUndoMerge();
    }
  } catch (e) {
    console.error('undoLastPersonMerge error:', e);
    // The undo command rejects on a backend failure, so the user has to be
    // told - otherwise the click looks like it did nothing.
    toast.error(String(e));
  }
}
const selectedPerson = ref<any>(null);
const isRenamingPerson = ref(false);
const originalPersonName = ref('');
const personInputRef = ref<HTMLInputElement[]>([]);
const isIndexing = ref(false);
const indexProgress = ref({
  current: 0,
  total: 0,
  faces_found: 0,
  phase: 'indexing'
});
const clusterProgress = ref({
  phase: '',
  current: 0,
  total: 0
});

// Indexing throughput (images per second). The backend reports it with each
// progress event; when it is missing (older event) derive it from the delta
// between two progress updates.
const derivedRate = ref(0);
let lastProgressAt = 0;
let lastProgressCurrent = 0;
watch(() => indexProgress.value.current, (current: number) => {
  const now = Date.now();
  if (lastProgressAt && current > lastProgressCurrent) {
    const seconds = (now - lastProgressAt) / 1000;
    if (seconds >= 0.2) {
      derivedRate.value = (current - lastProgressCurrent) / seconds;
    }
  }
  lastProgressAt = now;
  lastProgressCurrent = current;
});
const indexingThroughput = computed(() => {
  if (!isIndexing.value || indexProgress.value.phase !== 'indexing') return '';
  const reported = Number((indexProgress.value as any).processed_per_sec) || 0;
  const rate = reported > 0 ? reported : derivedRate.value;
  if (!rate || !Number.isFinite(rate) || rate <= 0) return '';
  return translate('face_index.throughput', { rate: rate.toFixed(1) });
});
const incompleteCount = ref(0);
const personContextMenus = ref<Record<number, any>>({});
const isLoadingPersons = ref(true);
const isLoadingMorePersons = ref(false);
const hasMorePersons = ref(false);
const allPersonCount = ref(0);
// The search term is shared with the cluster grid, so both panels filter
// on the same query.
const { search: personSearch, openPerson, revision, invalidateClusters, level: personBrowseLevel } = usePersonBrowse();
// Disable search only for a truly empty library; never lock it on a zero-match
// search (allPersonCount now reflects the query), so the user can always clear it.
const personSearchDisabled = computed(
  () => !isLoadingPersons.value && allPersonCount.value === 0 && !personSearch.value,
);

let personLoadRequest = 0;
let personSearchTimer: ReturnType<typeof setTimeout> | null = null;
let isPersonMounted = true;

function handlePersonContextMenu(person: any, event: MouseEvent) {
  selectPerson(person);
  personContextMenus.value[person.id]?.open?.(event.clientX, event.clientY);
}

// Event listener unsubscribe functions
let unlistenProgress: (() => void) | null = null;
let unlistenFinished: (() => void) | null = null;
let unlistenCluster: (() => void) | null = null;

const sortedPersons = computed(() => allPersons.value);

// Computed property to format cluster progress text using i18n
const { t } = useI18n();
const getPersonDisplayName = (person: any) => person?.name || t('menu.person.unnamed');
const clusterProgressText = computed(() => {
  const { phase, current, total } = clusterProgress.value;
  switch (phase) {
    case 'graph':
      return t('face_index.cluster_graph', { percent: current });
    case 'iterate':
      return t('face_index.cluster_iterate', { current, total });
    case 'converged':
      return t('face_index.cluster_converged', { current });
    case 'merge':
      return t('face_index.cluster_merge', { current, total });
    case 'assign':
      return t('face_index.cluster_assign', { current, total });
    case 'thumbnail':
      return t('face_index.cluster_thumbnail');
    default:
      return '';
  }
});

const personPanelMenuItems = computed(() => [
  {
    label: localeMsg.value.menu.person.index_faces,
    icon: IconUpdate,
    action: () => clickIndexFaces(),
    disabled: isIndexing.value,
  },
  {
    label: localeMsg.value.menu.person.index_faces_hq,
    icon: IconUpdate,
    action: () => clickIndexFaces('accurate'),
    disabled: isIndexing.value,
  },
  {
    label: localeMsg.value.menu.person.index_faces_ultra,
    icon: IconUpdate,
    action: () => clickIndexFaces('ultra'),
    disabled: isIndexing.value,
  },
  { label: "-", action: null },
  {
    label: localeMsg.value.menu.person.reset_index,
    icon: IconRestore,
    action: () => clickResetFaces(),
    disabled: isIndexing.value,
  },
  { label: "-", action: null },
  {
    label: `${t('menu.person.unassigned')} (${unassignedCount.value})`,
    icon: IconPerson,
    action: () => openUnassigned(),
    disabled: isIndexing.value,
  },
  {
    label: t('menu.person.undo_merge'),
    icon: IconRestore,
    action: () => clickUndoMerge(),
    disabled: isIndexing.value || !canUndoMerge.value,
  },
]);

// message boxes
const showDeletePersonMsgbox = ref(false);
const showResetFacesMsgbox = ref(false);
const showMergeDialog = ref(false);
const mergeSource = ref<any>(null);
const mergeTarget = ref<any>(null);
const mergeCandidates = ref<any[]>([]);
const mergeSearch = ref('');
const mergeLoading = ref(false);
const mergeBusy = ref(false);
let mergeSearchTimer: ReturnType<typeof setTimeout> | null = null;

async function loadMergeCandidates() {
  mergeLoading.value = true;
  try {
    const page = await getPersonsPage({
      sort: config.settings.personSort,
      offset: 0,
      limit: 100,
      search: mergeSearch.value.trim(),
      refreshSummary: null,
    });
    if (page) {
      mergeCandidates.value = page.persons.filter((p: any) => p.id !== mergeSource.value?.id);
    }
  } finally {
    mergeLoading.value = false;
  }
}

function openMergeDialog(person: any) {
  if (!person) return;
  mergeSource.value = person;
  mergeTarget.value = null;
  mergeSearch.value = '';
  showMergeDialog.value = true;
  void loadMergeCandidates();
}

function closeMergeDialog() {
  showMergeDialog.value = false;
  mergeSource.value = null;
  mergeTarget.value = null;
  mergeCandidates.value = [];
  if (mergeSearchTimer) {
    clearTimeout(mergeSearchTimer);
    mergeSearchTimer = null;
  }
}

watch(mergeSearch, () => {
  if (!showMergeDialog.value) return;
  if (mergeSearchTimer) clearTimeout(mergeSearchTimer);
  mergeSearchTimer = setTimeout(() => {
    mergeSearchTimer = null;
    void loadMergeCandidates();
  }, 200);
});

async function confirmMergePersons() {
  if (!mergeSource.value || !mergeTarget.value || mergeBusy.value) return;
  mergeBusy.value = true;
  const source = mergeSource.value;
  const target = mergeTarget.value;
  try {
    const moved = await mergePersons(source.id, target.id);
    if (moved === null || moved === undefined) return;
    const selectedWasSource = selectedPerson.value?.id === source.id
      || libConfig.person?.id === source.id;
    if (selectedWasSource && personBrowseLevel.value === 'photos') {
      // The scope follows the survivor BEFORE the list reloads. The reload
      // asks the backend whether the selected person is still visible, and
      // the merged source is gone - so a reload first would clear the
      // selection (and with it the photo layer) instead of following the
      // target. On the cluster grid there is no photo layer, so the user
      // stays where they are.
      selectPerson(target);
    }
    closeMergeDialog();
    // The merged person is gone, so the cluster list changed: the sidebar
    // and the grid reload through the revision.
    invalidateClusters();
    await refreshCanUndoMerge();
  } catch (error) {
    console.error('mergePersons error:', error);
    // The merge command rejects on a backend failure, so the user has to be
    // told - otherwise the dialog just stays open with no explanation.
    toast.error(String(error));
  } finally {
    mergeBusy.value = false;
  }
}

// more menuitems
const getMoreMenuItems = () => [
  {
    label: localeMsg.value.menu?.person?.rename || 'Rename',
    icon: IconRename,
    action: () => startRenamePerson(selectedPerson.value),
  },
  {
    label: localeMsg.value.menu?.person?.merge || 'Merge into...',
    icon: IconLink,
    action: () => openMergeDialog(selectedPerson.value),
  },
  { label: "-", action: null },
  {
    label: t('menu.album.remove'),
    icon: IconRemove,
    action: () => {
      showDeletePersonMsgbox.value = true;
    },
  },
];

onMounted(async () => {
  loadPersons();
  checkFaceStats();
  // The sidebar can be opened on a library that already has a merge to undo.
  void refreshCanUndoMerge();
  
  // Check if indexing is already running and restore progress
  const [isRunning, progress] = await isFaceIndexing();
  
  if (isRunning) {
    isIndexing.value = true;
    if (progress) {
      indexProgress.value = progress;
    }
  }
  
  // Set up event listeners for face indexing progress
  unlistenProgress = await listenFaceIndexProgress((event: any) => {
    isIndexing.value = true; // Show overlay when receiving progress events
    indexProgress.value = event.payload;
  });
  
  unlistenFinished = await listenFaceIndexFinished((event: any) => {
    isIndexing.value = false;
    indexProgress.value = { current: 0, total: 0, faces_found: 0, phase: 'indexing' };
    clusterProgress.value = { phase: '', current: 0, total: 0 };
    // The backend logs clustering failures but still finishes: surface them.
    if (event?.payload?.error) {
      toast.error(`${translate('face_index.cluster_failed')}: ${event.payload.error}`);
    }
    // Reload persons after indexing completes - the clusters were rebuilt.
    invalidateClusters();
    checkFaceStats();
  });
  
  // Listen for detailed clustering progress
  unlistenCluster = await listenClusterProgress((event: any) => {
    clusterProgress.value = event.payload;
  });
});

watch(() => config.settings.personSort, () => {
  loadPersons();
});

watch(personSearch, () => {
  if (personSearchTimer) clearTimeout(personSearchTimer);
  personLoadRequest++;
  allPersons.value = [];
  hasMorePersons.value = false;
  isLoadingPersons.value = true;
  isLoadingMorePersons.value = false;
  personSearchTimer = setTimeout(() => {
    personSearchTimer = null;
    void loadPersons();
  }, 200);
});

// A merge or an undo changed the cluster list, so the sidebar has to reload.
watch(
  () => revision.value,
  () => {
    void loadPersons(true, true);
    // The cluster grid can merge or undo too, so the sidebar's undo entry
    // point has to follow the same revision - otherwise the menu item stays
    // disabled after a merge that happened in the grid.
    void refreshCanUndoMerge();
  },
);

onUnmounted(() => {
  isPersonMounted = false;
  personLoadRequest++;
  if (personSearchTimer) clearTimeout(personSearchTimer);
  if (unlistenProgress) unlistenProgress();
  if (unlistenFinished) unlistenFinished();
  if (unlistenCluster) unlistenCluster();
});

async function loadPersons(reset = true, validateSelectedPerson = false) {
  if (!reset && (!hasMorePersons.value || isLoadingMorePersons.value || isLoadingPersons.value)) return;

  const requestId = reset ? ++personLoadRequest : personLoadRequest;
  const libraryId = libConfig._libraryId;
  const search = personSearch.value.trim();
  if (reset) {
    isLoadingPersons.value = true;
    allPersons.value = [];
    hasMorePersons.value = false;
  } else {
    isLoadingMorePersons.value = true;
  }

  try {
    const page = await getPersonsPage({
      sort: config.settings.personSort,
      offset: reset ? 0 : allPersons.value.length,
      limit: PERSON_PAGE_SIZE,
      search,
      refreshSummary: validateSelectedPerson
        ? { selectedPersonId: libConfig.person?.id ?? null }
        : null,
    });
    if (!isPersonMounted || requestId !== personLoadRequest || libraryId !== libConfig._libraryId) return;

    if (page) {
      const selectedPersonWasFiltered = validateSelectedPerson && page.selected_person_visible === false;
      if (selectedPersonWasFiltered) {
        selectedPerson.value = null;
        if (libConfig.person) {
          libConfig.person.id = null;
          libConfig.person.name = null;
        }
      }
      allPersons.value = reset
        ? page.persons
        : [...allPersons.value, ...page.persons];
      hasMorePersons.value = page.has_more;
      // `total` is the search-filtered visible count, so the header reflects the query.
      allPersonCount.value = page.total;
      if (allPersons.value.length > 0 && !selectedPerson.value && !selectedPersonWasFiltered) {
        const index = allPersons.value.findIndex(p => p.id === libConfig.person?.id);
        // Highlight the remembered person, but stay on the cluster grid: the
        // grid is the default view of the people section.
        selectedPerson.value = allPersons.value[index >= 0 ? index : 0];
      }
    } else if (libConfig.person) {
      libConfig.person.id = null;
    }
  } finally {
    if (requestId === personLoadRequest) {
      isLoadingPersons.value = false;
      isLoadingMorePersons.value = false;
    }
  }
}

function handlePersonListScroll(event: Event) {
  const target = event.currentTarget as HTMLElement;
  if (target.scrollTop + target.clientHeight < target.scrollHeight - 24) return;
  void loadPersons(false);
}

function selectPerson(person: any) {
  if (isRenamingPerson.value) return;
  selectedPerson.value = person;
  openPerson(person.id, person.name);
}

function startRenamePerson(person: any) {
  if (!person || isRenamingPerson.value) return;
  // A rename is a sidebar action: it must not open the person's photo
  // layer, because the user may be on the cluster grid.
  selectedPerson.value = person;
  isRenamingPerson.value = true;
  originalPersonName.value = person.name || '';
  nextTick(() => {
    const input = Array.isArray(personInputRef.value) ? personInputRef.value[0] : personInputRef.value;
    input?.focus();
    input?.select();
  });
}

async function handleRenamePerson() {
  if (!isRenamingPerson.value) return;

  const newName = selectedPerson.value?.name?.trim() || '';

  if (newName.length === 0 || newName === originalPersonName.value) {
    isRenamingPerson.value = false;
    if (selectedPerson.value) {
      selectedPerson.value.name = originalPersonName.value;
    }
    return;
  }

  const result = await renamePerson(selectedPerson.value.id, newName);
  if (result) {
    isRenamingPerson.value = false;
    await loadPersons();
  }
}

function cancelRenamePerson() {
  if (selectedPerson.value) {
    selectedPerson.value.name = originalPersonName.value;
  }
  isRenamingPerson.value = false;
}

async function clickDeletePerson() {
  if (selectedPerson.value) {
    showDeletePersonMsgbox.value = false;
    const result = await deletePerson(selectedPerson.value.id);
    if (result) {
      const index = allPersons.value.findIndex(p => p.id === selectedPerson.value.id);
      allPersons.value = allPersons.value.filter(p => p.id !== selectedPerson.value.id);
      allPersonCount.value = Math.max(0, allPersonCount.value - 1);
      if (index > 0) {
        selectPerson(allPersons.value[index - 1]);
      } else if (index === 0) {
        if (allPersons.value.length > 0) {
          selectPerson(allPersons.value[0]);
        } else {
          selectedPerson.value = null;
          if (libConfig.person) {
            libConfig.person.id = null;
          }
        }
      } else {
        selectedPerson.value = null;
        if (libConfig.person) {
          libConfig.person.id = null;
        }
      }
    }
  }
}

// Called from title bar context menu
async function clickIndexFaces(modelProfile?: string) {
  if (isIndexing.value || modelPackInstalling.value) {
    return;
  }

  // The distributed package ships without the insightface weights (license:
  // non-commercial research only). Offer the on-demand official download and
  // wait for consent before any indexing call.
  const packReady = await ensureFaceModelPack(modelProfile);
  if (!packReady) {
    return;
  }

  isIndexing.value = true;
  try {
    // Get cluster threshold from array using index
    const face = config.settings.face;
    // The accurate (ArcFace R50) and ultra (ArcFace R100) profiles cluster
    // tighter: their genuine-pair similarity distribution sits higher, so the
    // fast-profile thresholds would over-merge. Pass the backend default by
    // omitting the epsilon.
    const useProfileDefaults = modelProfile === 'accurate' || modelProfile === 'ultra';
    const thresholdIndex = face?.clusterThresholdIndex ?? 2; // Default: Medium (index 2)
    // Use getter for thresholds to ensure we get the latest values, even if state is old
    const thresholds = config.faceClusterThresholds ?? [0.42, 0.52, 0.60, 0.68];
    const clusterEpsilon = useProfileDefaults ? null : (thresholds[thresholdIndex] ?? 0.60);
    await indexFaces(clusterEpsilon, undefined, modelProfile, face?.autoCalibrate !== false);
    // The indexing rebuilds the clusters, so the cluster list changed.
    invalidateClusters();
    await checkFaceStats();
  } catch (e) {
    console.error('indexFaces error:', e);
    isIndexing.value = false;
  }
}

// Cancel face indexing
async function clickCancelIndex() {
  await cancelFaceIndex();
}

// --- face model packs (on-demand official insightface download) --------------

// Pending consent request: which pack the user was about to need, and with
// which model profile the indexing run should resume after installation.
const modelPackPending = ref<{ pack: string; profile?: string } | null>(null);
const modelPackStatus = ref<any>(null);
const modelPackInstalling = ref(false);
const modelPackProgress = ref<{ done: number; total: number } | null>(null);
const modelPackError = ref('');

const modelPackPercent = computed<number | null>(() => {
  const progress = modelPackProgress.value;
  if (!progress || !progress.total) return null;
  return Math.min(100, Math.round((progress.done / progress.total) * 100));
});

// Returns true when the pack for the requested profile is installed and the
// caller can proceed; shows the consent dialog and returns false otherwise.
async function ensureFaceModelPack(modelProfile?: string): Promise<boolean> {
  try {
    const status = await faceModelPackStatus();
    const pack = modelProfile === 'ultra' ? 'ultra' : modelProfile === 'accurate' ? 'accurate' : 'fast';
    const installed = pack === 'ultra'
      ? status.ultra_installed
      : pack === 'accurate'
        ? status.accurate_installed
        : status.fast_installed;
    if (installed) {
      return true;
    }
    modelPackStatus.value = status;
    modelPackError.value = '';
    modelPackProgress.value = null;
    modelPackPending.value = { pack, profile: modelProfile };
    return false;
  } catch (error) {
    // Status probe failed (old backend / IPC hiccup): fail open and let the
    // indexing call surface whatever the backend reports.
    console.error('faceModelPackStatus failed:', error);
    return true;
  }
}

async function confirmModelPackDownload() {
  const pending = modelPackPending.value;
  if (!pending || modelPackInstalling.value) return;
  modelPackInstalling.value = true;
  modelPackError.value = '';
  try {
    await faceModelPackInstall(pending.pack, true);
    const { profile } = pending;
    modelPackPending.value = null;
    modelPackProgress.value = null;
    await clickIndexFaces(profile);
  } catch (error: any) {
    modelPackError.value = String(error?.message || error);
  } finally {
    modelPackInstalling.value = false;
  }
}

function closeModelPackDialog() {
  if (modelPackInstalling.value) return;
  modelPackPending.value = null;
  modelPackProgress.value = null;
  modelPackError.value = '';
}

onMounted(() => {
  void listenFaceModelPackProgress((event: any) => {
    const payload = event?.payload;
    if (payload) {
      modelPackProgress.value = { done: payload.done ?? 0, total: payload.total ?? 0 };
    }
  });
});

// Reset faces
async function clickResetFaces() {
  showResetFacesMsgbox.value = true;
}

async function onResetFacesConfirm() {
  showResetFacesMsgbox.value = false;
  
  // Reset selection and config
  selectedPerson.value = null;
  if (libConfig.person) {
    libConfig.person.id = null;
    libConfig.person.name = null;
  }

  await resetFaces();
  if (personSearch.value) {
    personSearch.value = '';
    await nextTick();
    if (personSearchTimer) clearTimeout(personSearchTimer);
    personSearchTimer = null;
  }
  allPersonCount.value = 0;
  // The reset dropped every cluster, so the cluster list changed.
  invalidateClusters();
  checkFaceStats();
}

async function checkFaceStats() {
  const stats = await getFaceStats();
  if (stats) {
    incompleteCount.value = stats.unprocessed;
  }
}

useLibraryChangeRefresh(() => {
  void loadPersons(true, true);
  void checkFaceStats();
});

// Only refresh the active view. Inactive panel data is refreshed on re-entry.

watch(() => [config.main.sidebarIndex, libConfig.activePane], () => {
  if (libConfig.activePane === 'main' && config.main.sidebarIndex === SIDEBAR.PERSON) {
    void loadPersons(true, true);
    void checkFaceStats();
  }
});

defineExpose({
  clickIndexFaces,
  clickCancelIndex,
  loadPersons,
  clickResetFaces,
  isIndexing,
});

</script>
