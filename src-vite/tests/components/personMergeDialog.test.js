import { describe, expect, it } from 'vitest';
import { mount } from '@vue/test-utils';
import PersonMergeDialog from '@/components/PersonMergeDialog.vue';
import ModalDialog from '@/components/ModalDialog.vue';

const CLUSTERS = [
  { id: 1, name: 'Person 1', count: 3, thumbnail: null },
  { id: 2, name: 'Person 2', count: 42, thumbnail: null },
];

const CLUSTERS_WITH_THUMBNAILS = [
  { id: 1, name: 'Person 1', count: 3, thumbnail: 'QUJD' },
  { id: 2, name: 'Person 2', count: 42, thumbnail: null },
];

// The shared dialog shell teleports its content to the body, so the tests
// stub it the same way the other dialog tests in this repo do.
const ModalDialogStub = {
  props: ['title', 'subtitle', 'scrollable', 'hideClose', 'positionKey'],
  emits: ['cancel'],
  template: '<div><slot /></div>',
};

function mountDialog(clusters = CLUSTERS) {
  return mount(PersonMergeDialog, {
    props: { clusters, busy: false },
    global: {
      mocks: { $t: (key) => key },
      stubs: { ModalDialog: ModalDialogStub },
    },
  });
}

describe('PersonMergeDialog', () => {
  it('keeps the cluster with the most faces by default', () => {
    const wrapper = mountDialog();
    const checked = wrapper
      .findAll('input[type="radio"]')
      .filter((radio) => radio.element.checked);
    expect(checked).toHaveLength(1);
    expect(checked[0].attributes('data-testid')).toBe('merge-target-2');
  });

  it('emits the chosen target and no name when the field stays empty', async () => {
    const wrapper = mountDialog();
    await wrapper.find('[data-testid="merge-name-input"]').setValue('');
    await wrapper.find('[data-testid="merge-confirm"]').trigger('click');
    const emitted = wrapper.emitted('confirm');
    expect(emitted).toBeTruthy();
    expect(emitted[0][0]).toEqual({ targetId: 2, newName: null });
  });

  it('emits the new name when the field is filled', async () => {
    const wrapper = mountDialog();
    await wrapper.find('[data-testid="merge-name-input"]').setValue('Alice');
    await wrapper.find('[data-testid="merge-confirm"]').trigger('click');
    const emitted = wrapper.emitted('confirm');
    expect(emitted[0][0]).toEqual({ targetId: 2, newName: 'Alice' });
  });

  it('emits cancel without confirming', async () => {
    const wrapper = mountDialog();
    await wrapper.find('[data-testid="merge-cancel"]').trigger('click');
    expect(wrapper.emitted('cancel')).toBeTruthy();
    expect(wrapper.emitted('confirm')).toBeFalsy();
  });

  it('uses the shared dialog shell', () => {
    const wrapper = mountDialog();
    const shell = wrapper.findComponent(ModalDialog);
    expect(shell.exists()).toBe(true);
    expect(shell.props('title')).toBe('menu.person.merge_dialog_title');
  });

  it('forwards the close of the shell to cancel', async () => {
    const wrapper = mountDialog();
    wrapper.findComponent(ModalDialog).vm.$emit('cancel');
    await wrapper.vm.$nextTick();
    expect(wrapper.emitted('cancel')).toBeTruthy();
    expect(wrapper.emitted('confirm')).toBeFalsy();
  });

  it('keeps the typed name when the cluster list is reloaded', async () => {
    const wrapper = mountDialog();
    await wrapper.find('[data-testid="merge-name-input"]').setValue('Alice');

    // The grid replaces the cluster array on every reload, so the dialog gets
    // a new array with the same clusters.
    await wrapper.setProps({ clusters: CLUSTERS.map((cluster) => ({ ...cluster })) });

    expect(wrapper.find('[data-testid="merge-name-input"]').element.value).toBe('Alice');
  });

  it('keeps the chosen survivor when the cluster list is reloaded', async () => {
    const wrapper = mountDialog();
    await wrapper.find('[data-testid="merge-target-1"]').setValue(true);
    expect(wrapper.find('[data-testid="merge-target-1"]').element.checked).toBe(true);

    await wrapper.setProps({ clusters: CLUSTERS.map((cluster) => ({ ...cluster })) });

    // The survivor must not silently switch back to the largest cluster.
    expect(wrapper.find('[data-testid="merge-target-1"]').element.checked).toBe(true);
  });

  it('resets the form when the set of clusters really changes', async () => {
    const wrapper = mountDialog();
    await wrapper.find('[data-testid="merge-name-input"]').setValue('Alice');

    await wrapper.setProps({
      clusters: [...CLUSTERS, { id: 3, name: 'Person 3', count: 1, thumbnail: null }],
    });

    expect(wrapper.find('[data-testid="merge-name-input"]').element.value).toBe('');
  });

  it('shows the face thumbnail of every cluster', () => {
    const wrapper = mountDialog(CLUSTERS_WITH_THUMBNAILS);
    const thumbnail = wrapper.find('[data-testid="merge-thumb-1"]');
    expect(thumbnail.exists()).toBe(true);
    expect(thumbnail.attributes('src')).toBe('data:image/jpeg;base64,QUJD');
    // A cluster without a thumbnail gets the placeholder instead.
    expect(wrapper.find('[data-testid="merge-thumb-2"]').element.tagName).toBe('DIV');
  });
});
