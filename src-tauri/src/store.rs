// Persistence. accounts.json holds settings plus per-account metadata; each account's secrets
// are AES-256-GCM encrypted. The key is either held in the OS keychain (Windows Credential
// Manager / macOS Keychain / Linux Secret Service) or derived from a master password with
// Argon2id. There is deliberately NO plaintext-key fallback: if the keychain can't be used the
// app reports a problem instead of quietly writing the key to disk.
use std::{collections::HashMap, fs, path::Path};

use aes_gcm::{
    aead::{Aead, KeyInit},
    Aes256Gcm, Nonce,
};
use argon2::{Algorithm, Argon2, Params, Version};
use base64::{engine::general_purpose::STANDARD, Engine};
use rand::RngCore;
use serde::{Deserialize, Serialize};

use crate::group::LaunchGroup;
use crate::jagex::{Character, Tokens};

#[derive(Serialize, Deserialize, Clone, Default)]
pub struct Secrets {
    pub tokens: Option<Tokens>,
    pub session_id: Option<String>,
    /// For accounts imported from a credentials.properties file: the JX_* values to hand to the
    /// client at launch (JX_SESSION_ID plus JX_ACCESS_TOKEN / JX_REFRESH_TOKEN when present).
    #[serde(default)]
    pub cred_env: HashMap<String, String>,
    /// For the single "Imported credentials" group: character id -> JX_* values to hand to the
    /// client for that character. Supersedes `cred_env`, which is only read to migrate old data.
    #[serde(default)]
    pub imported: HashMap<String, HashMap<String, String>>,
}

#[derive(Serialize, Deserialize, Clone)]
pub struct Account {
    pub id: String,
    pub name: String,
    /// Directory / store id for this account's isolated webview data.
    pub partition: String,
    #[serde(default)]
    pub characters: Vec<Character>,
    #[serde(default)]
    pub secrets: Option<String>,
    /// True for accounts created from an imported credentials.properties file. These have a
    /// fixed session and cannot be refreshed; re-import a fresh file when it expires.
    #[serde(default)]
    pub imported: bool,
    /// User-chosen label shown instead of `name` (which stays visible beside it).
    #[serde(default)]
    pub nickname: Option<String>,
    /// When the characters were last re-read from Jagex (ms since the Unix epoch).
    #[serde(default)]
    pub last_refreshed: Option<i64>,
}

#[derive(Serialize, Deserialize, Clone)]
pub struct Settings {
    pub client: String,
    pub paths: HashMap<String, String>,
    /// Extra command-line launch options per client (e.g. RuneLite's `--profile`, `-J-Xmx2g`).
    #[serde(default)]
    pub args: HashMap<String, String>,
}

pub struct Store {
    pub settings: Settings,
    pub accounts: Vec<Account>,
    pub security: Security,
    pub groups: Vec<LaunchGroup>,
}

#[derive(Deserialize, Default)]
struct StoreFile {
    #[serde(default)]
    groups: Vec<LaunchGroup>,
    /// 0.4.0 kept a single group here; it is carried over into `groups` on load.
    #[serde(default)]
    group: Option<LaunchGroup>,
    settings: Option<Settings>,
    #[serde(default)]
    security: Security,
    #[serde(default)]
    accounts: Vec<Account>,
}

/// Where the Jagex Launcher may have installed a game (`rel` is relative to its `Games` folder):
/// the usual Program Files spots, then the same two folders on every other drive letter.
#[cfg_attr(not(target_os = "windows"), allow(dead_code))]
pub fn windows_install_candidates(rel: &str) -> Vec<String> {
    let mut out = Vec::new();
    for pf in ["C:\\Program Files (x86)", "C:\\Program Files"] {
        out.push(format!("{pf}\\Jagex Launcher\\Games\\{rel}"));
    }
    for d in 'D'..='Z' {
        for pf in ["Program Files (x86)", "Program Files"] {
            out.push(format!("{d}:\\{pf}\\Jagex Launcher\\Games\\{rel}"));
        }
    }
    out
}

/// First candidate that exists; otherwise the first one, so the settings show where we looked.
#[cfg_attr(not(target_os = "windows"), allow(dead_code))]
pub fn jagex_game_path(candidates: &[String]) -> String {
    candidates.iter().find(|p| Path::new(p).exists()).or_else(|| candidates.first()).cloned().unwrap_or_default()
}

/// Client ids MultiJag knows about (keys of `Settings::paths` / `Settings::args`).
pub const CLIENTS: [&str; 3] = ["runelite", "official", "rs3"];

pub fn default_paths() -> HashMap<String, String> {
    let exists = |p: &str| Path::new(p).exists();
    let first = |cands: &[String]| cands.iter().find(|p| exists(p)).cloned().unwrap_or_default();

    #[cfg(target_os = "windows")]
    let (runelite, official, rs3) = {
        let local = std::env::var("LOCALAPPDATA").unwrap_or_default();
        (
            format!("{local}\\RuneLite\\RuneLite.exe"),
            jagex_game_path(&windows_install_candidates("Old School RuneScape\\Client\\osclient.exe")),
            jagex_game_path(&windows_install_candidates("RuneScape\\RuneScape.exe")),
        )
    };
    #[cfg(target_os = "macos")]
    let (runelite, official, rs3) = ("/Applications/RuneLite.app/Contents/MacOS/RuneLite".to_string(), String::new(), String::new());
    #[cfg(all(unix, not(target_os = "macos")))]
    let (runelite, official, rs3) = {
        let home = std::env::var("HOME").unwrap_or_default();
        (
            first(&[
                "/usr/bin/runelite".into(),
                "/usr/local/bin/runelite".into(),
                format!("{home}/.local/bin/runelite"),
                format!("{home}/.local/share/RuneLite/RuneLite.AppImage"),
            ]),
            String::new(),
            first(&[format!("{home}/Jagex/launcher/rs2client")]),
        )
    };
    let _ = first;

    HashMap::from([("runelite".to_string(), runelite), ("official".to_string(), official), ("rs3".to_string(), rs3)])
}

impl Store {
    pub fn load(dir: &Path) -> Self {
        let file: StoreFile = fs::read_to_string(dir.join("accounts.json"))
            .ok()
            .and_then(|s| serde_json::from_str(&s).ok())
            .unwrap_or_default();
        let mut paths = default_paths();
        let mut client = "runelite".to_string();
        let mut args = HashMap::new();
        if let Some(s) = file.settings {
            client = s.client;
            args = s.args;
            // Keep saved paths, but let detected defaults fill any that are empty.
            for (k, v) in s.paths {
                if !v.is_empty() {
                    paths.insert(k, v);
                }
            }
        }
        let mut groups = file.groups;
        if let Some(old) = file.group {
            if groups.is_empty() && !old.members.is_empty() {
                groups.push(old);
            }
        }
        for g in &mut groups {
            if g.id.is_empty() {
                g.id = uuid::Uuid::new_v4().to_string();
            }
        }
        Store { settings: Settings { client, paths, args }, accounts: file.accounts, security: file.security, groups }
    }

    /// Writes accounts.json via a temp file + rename so a crash can't leave a half-written file.
    pub fn try_save(&self, dir: &Path) -> std::io::Result<()> {
        let json = serde_json::json!({ "settings": self.settings, "accounts": self.accounts, "security": self.security, "groups": self.groups });
        fs::create_dir_all(dir)?;
        let tmp = dir.join("accounts.json.tmp");
        fs::write(&tmp, serde_json::to_string_pretty(&json).unwrap_or_default())?;
        fs::rename(&tmp, dir.join("accounts.json"))
    }

    /// Best-effort save for ordinary changes. Security changes use `try_save` and check the result.
    /// Drops group members whose account or character has been removed.
    pub fn prune_group(&mut self) {
        let accounts = &self.accounts;
        for g in &mut self.groups {
            g.prune(|a, c| accounts.iter().any(|x| x.id == a && x.characters.iter().any(|ch| ch.account_id == c)));
        }
    }

    pub fn save(&self, dir: &Path) {
        let _ = self.try_save(dir);
    }
}

fn decode_key(s: &str) -> Option<[u8; 32]> {
    STANDARD.decode(s.trim()).ok()?.try_into().ok()
}

pub fn seal(key: &[u8; 32], secrets: &Secrets) -> String {
    let cipher = Aes256Gcm::new_from_slice(key).expect("32-byte key");
    let mut nonce = [0u8; 12];
    rand::thread_rng().fill_bytes(&mut nonce);
    let plain = serde_json::to_vec(secrets).unwrap_or_default();
    let ct = cipher.encrypt(Nonce::from_slice(&nonce), plain.as_ref()).unwrap_or_default();
    STANDARD.encode([nonce.as_slice(), ct.as_slice()].concat())
}

pub fn unseal(key: &[u8; 32], blob: &str) -> Option<Secrets> {
    let bytes = STANDARD.decode(blob).ok()?;
    if bytes.len() < 13 {
        return None;
    }
    let (nonce, ct) = bytes.split_at(12);
    let cipher = Aes256Gcm::new_from_slice(key).ok()?;
    let plain = cipher.decrypt(Nonce::from_slice(nonce), ct).ok()?;
    serde_json::from_slice(&plain).ok()
}

// ---- key management -------------------------------------------------------------------

#[derive(Serialize, Deserialize, Clone, Copy, Default, PartialEq, Eq, Debug)]
#[serde(rename_all = "lowercase")]
pub enum KeyMode {
    /// Key lives in the OS keychain.
    #[default]
    Keychain,
    /// Key is derived from a master password the user types.
    Password,
}

#[derive(Serialize, Deserialize, Clone, Default)]
#[serde(rename_all = "camelCase")]
pub struct Security {
    #[serde(default)]
    pub mode: KeyMode,
    /// Password mode: Argon2id salt (base64).
    #[serde(default)]
    pub salt: Option<String>,
    /// An encrypted empty `Secrets` blob. Decrypting it proves a key is the right one.
    #[serde(default)]
    pub check: Option<String>,
    /// Password mode: lock after this many idle minutes (0 = never).
    #[serde(default)]
    pub autolock_minutes: u32,
}

pub const MIN_PASSWORD_LEN: usize = 8;
const KEYCHAIN_SERVICE: &str = "multijag";
const KEYCHAIN_USER: &str = "master-key";

pub fn random_key() -> [u8; 32] {
    let mut k = [0u8; 32];
    rand::thread_rng().fill_bytes(&mut k);
    k
}

pub fn new_salt() -> [u8; 16] {
    let mut s = [0u8; 16];
    rand::thread_rng().fill_bytes(&mut s);
    s
}

pub fn b64(bytes: &[u8]) -> String {
    STANDARD.encode(bytes)
}

/// Argon2id: 64 MiB, 3 passes (about a third of a second on a typical PC). Tests use tiny
/// parameters so they run fast.
pub fn derive_key(password: &str, salt: &[u8]) -> Result<[u8; 32], String> {
    #[cfg(test)]
    let params = Params::new(8, 1, 1, Some(32));
    #[cfg(not(test))]
    let params = Params::new(64 * 1024, 3, 1, Some(32));
    let params = params.map_err(|e| e.to_string())?;
    let mut out = [0u8; 32];
    Argon2::new(Algorithm::Argon2id, Version::V0x13, params)
        .hash_password_into(password.as_bytes(), salt, &mut out)
        .map_err(|e| e.to_string())?;
    Ok(out)
}

pub fn make_check(key: &[u8; 32]) -> String {
    seal(key, &Secrets::default())
}

pub fn has_secrets(store: &Store) -> bool {
    store.accounts.iter().any(|a| a.secrets.is_some())
}

/// True if `key` is the key the stored data was encrypted with.
pub fn key_matches(store: &Store, key: &[u8; 32]) -> bool {
    if let Some(c) = &store.security.check {
        return unseal(key, c).is_some();
    }
    let mut any = false;
    for a in &store.accounts {
        if let Some(b) = &a.secrets {
            any = true;
            if unseal(key, b).is_some() {
                return true;
            }
        }
    }
    !any // nothing to contradict the key
}

/// Derives the key for `password` and checks it. Only looks at `Security`, so it can run
/// without holding the store lock.
pub fn password_key(sec: &Security, password: &str) -> Result<[u8; 32], String> {
    let salt = STANDARD.decode(sec.salt.as_deref().ok_or("No master password is set")?).map_err(|e| e.to_string())?;
    let check = sec.check.as_deref().ok_or("Password data is damaged")?;
    let key = derive_key(password, &salt)?;
    if unseal(&key, check).is_some() { Ok(key) } else { Err("Wrong password".into()) }
}

/// Re-encrypts every account's secrets from `old` to `new`. All-or-nothing: if any account
/// can't be decrypted nothing is changed.
pub fn rekey(store: &mut Store, old: Option<&[u8; 32]>, new: &[u8; 32]) -> Result<(), String> {
    let mut out = Vec::new();
    for (i, a) in store.accounts.iter().enumerate() {
        if let Some(b) = &a.secrets {
            let old = old.ok_or("Your saved accounts can't be read right now")?;
            let s = unseal(old, b).ok_or("Could not decrypt a saved account, so nothing was changed")?;
            out.push((i, seal(new, &s)));
        }
    }
    for (i, b) in out {
        store.accounts[i].secrets = Some(b);
    }
    Ok(())
}

fn keychain_entry() -> Result<keyring::Entry, String> {
    keyring::Entry::new(KEYCHAIN_SERVICE, KEYCHAIN_USER).map_err(|e| e.to_string())
}

/// Ok(None) means the keychain works but has no key yet. Err means it couldn't be used.
pub fn keychain_read() -> Result<Option<[u8; 32]>, String> {
    match keychain_entry()?.get_password() {
        Ok(p) => decode_key(&p).map(Some).ok_or_else(|| "the stored key is damaged".to_string()),
        Err(keyring::Error::NoEntry) => Ok(None),
        Err(e) => Err(e.to_string()),
    }
}

/// Stores the key and reads it back, so a backend that "succeeds" without persisting is caught.
pub fn keychain_write(key: &[u8; 32]) -> Result<(), String> {
    let e = keychain_entry()?;
    e.set_password(&STANDARD.encode(key)).map_err(|e| e.to_string())?;
    match keychain_read()? {
        Some(k) if &k == key => Ok(()),
        _ => Err("the keychain did not keep the key".into()),
    }
}

pub fn keychain_delete() {
    if let Ok(e) = keychain_entry() {
        let _ = e.delete_credential();
    }
}

/// Older versions fell back to a plaintext `master.key` file when the keychain failed.
fn legacy_key(dir: &Path) -> Option<[u8; 32]> {
    fs::read_to_string(dir.join("master.key")).ok().and_then(|s| decode_key(&s))
}

pub fn remove_legacy_key(dir: &Path) {
    let path = dir.join("master.key");
    if let Ok(m) = fs::metadata(&path) {
        let _ = fs::write(&path, vec![0u8; m.len() as usize]); // best-effort overwrite
        let _ = fs::remove_file(&path);
    }
}

const MSG_MISSING: &str = "Your saved accounts are encrypted with a key that isn't in the system keychain. This happens with a new or temporary Windows profile (including Windows Sandbox) or after the keychain was reset. Your data was not touched.";
const MSG_MISMATCH: &str = "The key in the system keychain doesn't match your saved accounts. Your data was not touched.";

pub enum Decision {
    Keychain([u8; 32]),
    /// Key from an old plaintext `master.key`. `migrate` = try to move it into the keychain.
    Legacy { key: [u8; 32], migrate: bool },
    /// First run: nothing to protect yet, so a new key may be created.
    Fresh,
    Problem(String),
}

/// The fail-closed rule. A new key is only ever created when there is nothing encrypted yet.
/// Any keychain error or missing key with existing data is reported, never papered over.
pub fn decide(keychain: Result<Option<[u8; 32]>, String>, legacy: Option<[u8; 32]>, store: &Store) -> Decision {
    let legacy = legacy.filter(|k| key_matches(store, k));
    match keychain {
        Ok(Some(k)) if key_matches(store, &k) => Decision::Keychain(k),
        Ok(Some(_)) => match legacy {
            Some(l) => Decision::Legacy { key: l, migrate: true },
            None => Decision::Problem(MSG_MISMATCH.into()),
        },
        Ok(None) => match legacy {
            Some(l) => Decision::Legacy { key: l, migrate: true },
            None if has_secrets(store) => Decision::Problem(MSG_MISSING.into()),
            None => Decision::Fresh,
        },
        Err(e) => match legacy {
            Some(l) => Decision::Legacy { key: l, migrate: false },
            None => Decision::Problem(format!("The system keychain isn't available ({e}). Your data was not touched.")),
        },
    }
}

pub enum Opened {
    Ready { key: [u8; 32], weak: bool },
    Locked,
    Problem(String),
}

pub fn open_vault(dir: &Path, store: &Store) -> Opened {
    if store.security.mode == KeyMode::Password {
        return Opened::Locked;
    }
    match decide(keychain_read(), legacy_key(dir), store) {
        Decision::Keychain(key) => {
            remove_legacy_key(dir);
            Opened::Ready { key, weak: false }
        }
        Decision::Legacy { key, migrate } => {
            let moved = migrate && keychain_write(&key).is_ok();
            if moved {
                remove_legacy_key(dir);
            }
            Opened::Ready { key, weak: !moved }
        }
        Decision::Fresh => {
            let key = random_key();
            match keychain_write(&key) {
                Ok(()) => Opened::Ready { key, weak: false },
                Err(e) => Opened::Problem(format!("The system keychain isn't available ({e}).")),
            }
        }
        Decision::Problem(m) => Opened::Problem(m),
    }
}
