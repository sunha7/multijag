// Thin wrapper over Tauri's IPC so ui.js sees the same `api` as before.
const { invoke } = window.__TAURI__.core;
const { listen } = window.__TAURI__.event;

const call = (cmd, args) => invoke(cmd, args).catch((e) => { throw new Error(typeof e === 'string' ? e : e.message || String(e)); });

window.api = {
  state: () => call('get_state'),
  addAccount: () => call('add_account'),
  importCredentials: () => call('import_credentials'),
  removeImportedCharacter: (characterId) => call('remove_imported_character', { characterId }),
  retryVault: () => call('retry_vault'),
  unlock: (password) => call('unlock', { password }),
  lock: () => call('lock'),
  setMasterPassword: (current, newPassword) => call('set_master_password', { current, newPassword }),
  removeMasterPassword: (current) => call('remove_master_password', { current }),
  setAutolock: (minutes) => call('set_autolock', { minutes }),
  resetCredentials: () => call('reset_credentials'),
  removeAccount: (id) => call('remove_account', { id }),
  refreshCharacters: (id) => call('refresh_characters', { id }),
  launch: (id, characterId) => call('launch', { id, characterId }),
  launchGroup: (id) => call('launch_group', { id }),
  deleteGroup: (id) => call('delete_group', { id }),
  reorderGroups: (ids) => call('reorder_groups', { ids }),
  launchFavourites: () => call('launch_favourites'),
  saveGroup: (group) => call('save_group', { group }),
  captureWindowPos: (characterId) => call('capture_window_pos', { characterId }),
  reorderAccounts: (ids) => call('reorder_accounts', { ids }),
  reorderCharacters: (id, ids) => call('reorder_characters', { id, ids }),
  setCharacterNickname: (id, characterId, nickname) => call('set_character_nickname', { id, characterId, nickname }),
  setAccountNickname: (id, nickname) => call('set_account_nickname', { id, nickname }),
  setFavorite: (id, characterId, favorite) => call('set_favorite', { id, characterId, favorite }),
  setHidden: (id, characterId, hidden) => call('set_hidden', { id, characterId, hidden }),
  checkUpdate: () => call('check_update'),
  openLink: (url) => call('open_link', { url }),
  setClient: (client) => call('set_client', { client }),
  setCharacterArgs: (id, characterId, client, args) => call('set_character_args', { id, characterId, client, args }),
  setArgs: (client, args) => call('set_args', { client, args }),
  browseClient: (client) => call('browse_client', { client }),
  onState: (fn) => listen('state', (e) => fn(e.payload)),
};
