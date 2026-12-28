<template>
  <div
    data-testid="person-sphere"
    class="relative grow overflow-hidden bg-base-200 select-none touch-none"
    @pointerdown="onPointerDown"
    @pointermove="onPointerMove"
    @pointerup="onPointerUp"
    @pointercancel="onPointerUp"
    @wheel.prevent="onWheel"
  >
    <div class="pointer-events-none absolute inset-0 flex items-center justify-center opacity-20">
      <div class="w-64 h-64 rounded-full border border-base-content/30" />
    </div>
    <button
      v-for="node in nodes"
      :key="node.cluster.id"
      :data-testid="'sphere-node-' + node.cluster.id"
      type="button"
      class="absolute rounded-full flex flex-col items-center justify-center bg-base-100/90 shadow cursor-pointer"
      :class="selectedIds.has(node.cluster.id) ? 'ring-2 ring-primary' : 'ring-1 ring-base-content/10'"
      :style="{
        left: node.left,
        top: node.top,
        width: node.size + 'px',
        height: node.size + 'px',
        opacity: node.opacity,
        zIndex: node.zIndex,
        transform: 'translate(-50%, -50%) scale(' + node.scale + ')'
      }"
      :title="node.cluster.name || $t('menu.person.unnamed')"
      @click.stop="onClick(node.cluster.id, $event)"
    >
      <img
        v-if="!thumbFailed.has(node.cluster.id)"
        :src="getPersonThumbUrl(node.cluster.id)"
        class="w-full h-full rounded-full object-cover"
        loading="lazy"
        decoding="async"
        alt=""
        draggable="false"
        @error="thumbFailed.add(node.cluster.id)"
      />
      <IconPerson v-else class="w-1/2 h-1/2 text-base-content/30" />
      <span
        :data-testid="'sphere-check-' + node.cluster.id"
        class="absolute -top-1 -right-1 w-4 h-4 rounded-full flex items-center justify-center text-[9px] bg-base-100/90 ring-1 ring-base-content/20"
        :class="selectedIds.has(node.cluster.id) ? 'bg-primary text-primary-content' : ''"
      >
        <span v-if="selectedIds.has(node.cluster.id)">✓</span>
      </span>
      <span class="absolute -bottom-5 whitespace-nowrap text-[10px] text-base-content/70">
        {{ node.cluster.name || $t('menu.person.unnamed') }} · {{ (node.cluster.count || 0).toLocaleString() }}
      </span>
    </button>

    <div
      v-if="!clusters.length"
      class="absolute inset-0 flex items-center justify-center text-sm text-base-content/40"
    >
      {{ $t('menu.person.grid_empty') }}
    </div>

    <div class="absolute bottom-2 right-2 flex items-center gap-1 text-[10px] text-base-content/40">
      <span>{{ $t('menu.person.sphere_hint') }}</span>
    </div>
  </div>
</template>

<script setup lang="ts">
import { computed, ref } from 'vue';
import { IconPerson } from '@/common/icons';
import { getPersonThumbUrl } from '@/common/utils';

const props = defineProps({
  clusters: { type: Array as () => any[], default: () => [] },
  selectedIds: { type: Object as () => Set<number>, default: () => new Set() },
});
const emit = defineEmits(['open-person', 'toggle-select']);
// Covers whose crop is not stored yet fall back to the icon.
const thumbFailed = ref<Set<number>>(new Set());

const yaw = ref(0.35);
const pitch = ref(0.2);
const zoom = ref(1.0);
const dragging = ref(false);
let lastX = 0;
let lastY = 0;
let moved = 0;

const GOLDEN_ANGLE = Math.PI * (3 - Math.sqrt(5));

function onPointerDown(event: PointerEvent) {
  dragging.value = true;
  moved = 0;
  lastX = event.clientX;
  lastY = event.clientY;
  (event.currentTarget as HTMLElement)?.setPointerCapture?.(event.pointerId);
}

function onPointerMove(event: PointerEvent) {
  if (!dragging.value) return;
  const dx = event.clientX - lastX;
  const dy = event.clientY - lastY;
  moved += Math.abs(dx) + Math.abs(dy);
  yaw.value += dx * 0.008;
  pitch.value = Math.max(-1.4, Math.min(1.4, pitch.value + dy * 0.008));
  lastX = event.clientX;
  lastY = event.clientY;
}

function onPointerUp() {
  dragging.value = false;
}

function onWheel(event: WheelEvent) {
  zoom.value = Math.max(0.6, Math.min(1.8, zoom.value - event.deltaY * 0.001));
}

function onClick(id: number, event: MouseEvent) {
  if (moved > 6) return;
  if (event.shiftKey || event.ctrlKey || event.metaKey) {
    emit('toggle-select', id);
  } else {
    emit('open-person', id);
  }
}

const nodes = computed(() => {
  const count = props.clusters.length;
  if (!count) return [];
  const cy = Math.cos(yaw.value);
  const sy = Math.sin(yaw.value);
  const cp = Math.cos(pitch.value);
  const sp = Math.sin(pitch.value);
  return props.clusters.map((cluster, index) => {
    // Fibonacci sphere: deterministic, evenly spaced nodes for any N.
    const y = count === 1 ? 0 : 1 - (index / (count - 1)) * 2;
    const ring = Math.sqrt(Math.max(0, 1 - y * y));
    const theta = GOLDEN_ANGLE * index;
    const x = Math.cos(theta) * ring;
    const z = Math.sin(theta) * ring;
    const rx = x * cy - z * sy;
    const rz = x * sy + z * cy;
    const ry = y * cp - rz * sp;
    const depth = y * sp + rz * cp;
    const perspective = 2.6 / (2.6 - depth * 0.7);
    const radius = 34 * zoom.value * perspective;
    return {
      cluster,
      left: `calc(50% + ${(rx * 34 * zoom.value * perspective).toFixed(1)}%)`,
      top: `calc(50% + ${(ry * 34 * zoom.value * perspective).toFixed(1)}%)`,
      size: Math.round(radius * 1.8),
      scale: Math.max(0.65, Math.min(1.3, perspective)),
      opacity: Math.max(0.45, Math.min(1.0, 0.7 + depth * 0.3)),
      zIndex: Math.round((depth + 1) * 100),
    };
  });
});
</script>
