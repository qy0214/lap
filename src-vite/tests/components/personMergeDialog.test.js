import { describe, expect, it } from 'vitest';
import { shallowMount } from '@vue/test-utils';
import PersonMergeDialog from '@/components/PersonMergeDialog.vue';

const CLUSTERS = [
  { id: 1, name: 'Person 1', count: 3, thumbnail: null },
  { id: 2, name: 'Person 2', count: 42, thumbnail: null },
];

function mountDialog(clusters = CLUSTERS) {
  return shallowMount(PersonMergeDialog, {
    props: { clusters, busy: false },
    global: { mocks: { $t: (key) => key } },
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
});
