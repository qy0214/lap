import { beforeEach, describe, expect, it, vi } from 'vitest';
import { flushPromises, mount } from '@vue/test-utils';
import { createPinia, setActivePinia } from 'pinia';
import { createI18n } from 'vue-i18n';

const { api, saveLastPickedLocation } = vi.hoisted(() => ({
  api: {
    editCaptureMetadata: vi.fn(),
    previewGeoLocation: vi.fn(),
    previewNativeCapture: vi.fn(),
    searchGeoLocations: vi.fn(),
  },
  saveLastPickedLocation: vi.fn(),
}));

vi.mock('@/common/api', () => api);
vi.mock('@/common/captureMetadata', async (importOriginal) => {
  const actual = await importOriginal();
  return { ...actual, saveLastPickedLocation };
});
vi.mock('@/stores/uiStore', () => ({
  useUIStore: () => ({ pushInputHandler: vi.fn(), removeInputHandler: vi.fn() }),
}));

import EditCaptureMetadataDialog from '@/components/EditCaptureMetadataDialog.vue';
import { libConfig } from '@/common/config';

const messages = {
  msgbox: { save: 'Save', cancel: 'Cancel' },
  file_info: {
    edit_taken_at: 'Edit capture time',
    edit_location_title: 'Edit location',
    taken_at: 'Taken at',
    invalid_date: 'Invalid date',
    reset: 'Reset',
    clear: 'Clear',
    reset_to_original_hint: 'Reset to original',
    capture_edit: {
      mode_set: 'Set',
      mode_shift: 'Shift',
      days: 'Days',
      hours: 'Hours',
      minutes: 'Minutes',
      seconds: 'Seconds',
      shift_forward: 'Forward',
      shift_backward: 'Backward',
      search_location_placeholder: 'Search location',
      no_location_results: 'No results',
      latitude: 'Latitude',
      longitude: 'Longitude',
      pick_gps_hint: 'Pick a point on the map',
    },
  },
};

const ModalDialogStub = { props: ['title', 'subtitle', 'scrollable', 'inert', 'positionKey'], emits: ['cancel'], template: '<div><slot /></div>' };
const DatePickerStub = {
  props: ['modelValue', 'withTime', 'size', 'disabled'],
  emits: ['update:modelValue', 'confirm'],
  template: '<input class="date-picker" :value="modelValue" @input="$emit(\'update:modelValue\', $event.target.value)" />',
  methods: { focus() {} },
};
const MapViewStub = {
  props: ['lat', 'lon', 'initialLat', 'initialLon', 'initialZoom', 'label', 'editable'],
  emits: ['pick', 'zoom'],
  template: '<div class="map-view-stub" />',
};

function mountDialog(props = {}) {
  const i18n = createI18n({ legacy: false, locale: 'en', missingWarn: false, fallbackWarn: false, messages: { en: messages } });
  return mount(EditCaptureMetadataDialog, {
    props: { files: [{ id: 1, name: 'a.jpg' }], mode: 'gps', ...props },
    global: {
      plugins: [i18n],
      stubs: { ModalDialog: ModalDialogStub, DatePicker: DatePickerStub, MapView: MapViewStub, Breadcrumb: true },
    },
  });
}

function buttonByText(wrapper, text) {
  return wrapper.findAll('button').find((button) => button.text().trim() === text);
}

describe('EditCaptureMetadataDialog', () => {
  beforeEach(() => {
    setActivePinia(createPinia());
    localStorage.clear();
    libConfig._libraryId = 'lib-x';
    Object.values(api).forEach((mock) => mock.mockReset());
    saveLastPickedLocation.mockReset();
    api.editCaptureMetadata.mockResolvedValue([{ id: 1, taken_date: 123 }]);
    api.previewGeoLocation.mockResolvedValue({ geo_name: 'Kyoto', geo_admin1: 'Kyoto', geo_admin2: null, geo_cc: 'JP' });
    api.previewNativeCapture.mockResolvedValue(null);
    api.searchGeoLocations.mockResolvedValue([]);
  });

  it('rejects out-of-range or half-filled coordinates before saving', async () => {
    const wrapper = mountDialog();
    await flushPromises();
    const save = wrapper.find('button[type="submit"]');
    expect(save.attributes('disabled')).toBeDefined();

    await wrapper.find('input[placeholder="-90 ~ 90"]').setValue('91');
    await wrapper.find('input[placeholder="-180 ~ 180"]').setValue('10');
    await flushPromises();
    expect(save.attributes('disabled')).toBeDefined();

    await wrapper.find('input[placeholder="-90 ~ 90"]').setValue('35');
    await wrapper.find('input[placeholder="-180 ~ 180"]').setValue('');
    await flushPromises();
    expect(save.attributes('disabled')).toBeDefined();

    await wrapper.find('form').trigger('submit');
    await flushPromises();
    expect(api.editCaptureMetadata).not.toHaveBeenCalled();
  });

  it('saves valid coordinates, resolves the preview and remembers the last pick', async () => {
    const wrapper = mountDialog();
    await flushPromises();
    await wrapper.find('input[placeholder="-90 ~ 90"]').setValue('35.0116');
    await wrapper.find('input[placeholder="-180 ~ 180"]').setValue('135.7681');
    await flushPromises();

    expect(api.previewGeoLocation).toHaveBeenCalledWith(35.0116, 135.7681);
    const save = wrapper.find('button[type="submit"]');
    expect(save.attributes('disabled')).toBeUndefined();
    await wrapper.find('form').trigger('submit');
    await flushPromises();

    expect(api.editCaptureMetadata).toHaveBeenCalledWith('lib-x', [1], {
      gpsMode: 'set',
      latitude: 35.0116,
      longitude: 135.7681,
    });
    expect(saveLastPickedLocation).toHaveBeenCalledWith(35.0116, 135.7681, 10);
    const saved = wrapper.emitted('saved');
    expect(saved).toHaveLength(1);
    expect(saved[0][1]).toEqual([{ id: 1, taken_date: 123 }]);
  });

  it('clears coordinates and submits an explicit clear payload', async () => {
    const wrapper = mountDialog({
      files: [{ id: 1, name: 'geo.jpg', gps_latitude: 12.345, gps_longitude: 67.89 }],
    });
    await flushPromises();
    const lat = wrapper.find('input[placeholder="-90 ~ 90"]');
    const lon = wrapper.find('input[placeholder="-180 ~ 180"]');
    expect(lat.element.value).toBe('12.345000');
    expect(lon.element.value).toBe('67.890000');

    await buttonByText(wrapper, 'Clear').trigger('click');
    await flushPromises();
    expect(lat.element.value).toBe('');
    expect(lon.element.value).toBe('');
    await wrapper.find('form').trigger('submit');
    await flushPromises();

    expect(api.editCaptureMetadata).toHaveBeenCalledWith('lib-x', [1], { gpsMode: 'clear' });
    expect(saveLastPickedLocation).not.toHaveBeenCalled();
  });

  it('restores native coordinates and submits an explicit reset payload', async () => {
    api.previewNativeCapture.mockResolvedValue({
      gps_latitude: 40.1,
      gps_longitude: 116.2,
      geo_name: 'Beijing',
      geo_admin1: 'Beijing',
      geo_admin2: null,
      geo_cc: 'CN',
    });
    const wrapper = mountDialog();
    await flushPromises();
    await buttonByText(wrapper, 'Reset').trigger('click');
    await flushPromises();

    expect(api.previewNativeCapture).toHaveBeenCalledWith('lib-x', 1);
    expect(wrapper.find('input[placeholder="-90 ~ 90"]').element.value).toBe('40.100000');
    expect(wrapper.find('input[placeholder="-180 ~ 180"]').element.value).toBe('116.200000');
    await wrapper.find('form').trigger('submit');
    await flushPromises();
    expect(api.editCaptureMetadata).toHaveBeenCalledWith('lib-x', [1], { gpsMode: 'reset' });
  });

  it('converts a date shift in days into seconds', async () => {
    const wrapper = mountDialog({ mode: 'date', files: [{ id: 1, name: 'a.jpg', taken_date: 1700000000 }] });
    await flushPromises();
    const shiftTab = wrapper.findAll('button[role="tab"]').find((button) => button.text().trim() === 'Shift');
    await shiftTab.trigger('click');
    const days = wrapper.findAll('input[type="number"]')[0];
    await days.setValue('1');
    await flushPromises();
    expect(wrapper.find('button[type="submit"]').attributes('disabled')).toBeUndefined();

    await wrapper.find('form').trigger('submit');
    await flushPromises();
    expect(api.editCaptureMetadata).toHaveBeenCalledWith('lib-x', [1], {
      dateMode: 'shift',
      dateOffsetSecs: 86400,
    });
  });
});
