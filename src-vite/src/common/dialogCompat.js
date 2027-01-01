import { invoke } from '@tauri-apps/api/core';

/**
 * Bridge for the frontend/Rust dialog plugin version skew.
 *
 * `@tauri-apps/plugin-dialog` 2.6.0 invokes `plugin:dialog|ask` and
 * `plugin:dialog|confirm`, but `tauri-plugin-dialog` 2.8.4 registers only
 * `open`, `save` and `message`. Its `allow-ask` / `allow-confirm` permissions
 * are deprecated aliases of `allow-message` and never grant `ask`/`confirm`,
 * so those calls are rejected by the Tauri 2 ACL before reaching Rust.
 *
 * Route both helpers through `plugin:dialog|message` with explicit button
 * layouts, which both versions agree on.
 */
function normalizeOptions(options) {
  if (typeof options === 'string') return { title: options };
  return options || {};
}

export async function ask(message, options) {
  const opts = normalizeOptions(options);
  const result = await invoke('plugin:dialog|message', {
    message: String(message),
    title: opts.title?.toString(),
    kind: opts.kind,
    buttons: 'YesNo',
  });
  return result === 'Yes';
}

export async function confirm(message, options) {
  const opts = normalizeOptions(options);
  const result = await invoke('plugin:dialog|message', {
    message: String(message),
    title: opts.title?.toString(),
    kind: opts.kind,
    buttons: 'OkCancel',
  });
  return result === 'Ok';
}
