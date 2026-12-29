#![cfg_attr(not(debug_assertions), windows_subsystem = "windows")]

mod group;
mod jagex;
mod store;
mod winpos;

use std::{
    collections::HashMap,
    fs,
    path::{Path, PathBuf},
    process::{Command, Stdio},
    sync::Mutex,
};

use serde::Serialize;
use tauri::{AppHandle, Emitter, Manager};

use group::{first_nonblank, LaunchGroup, WindowPos};
use jagex::Character;
use store::{
    b64, derive_key, has_secrets, keychain_delete, keychain_write, make_check, new_salt, open_vault, password_key, random_key,
    remove_legacy_key, rekey, seal, unseal, Account, KeyMode, Opened, Secrets, Security, Settings, Store, MIN_PASSWORD_LEN,
};

/// GitHub repository the in-app update check looks at (latest published release).
const REPO: &str = "sunha7/multijag";

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
struct UpdateInfo {
    current: String,
    latest: String,
    url: String,
    available: bool,
}

/// The unlocked encryption key (if any) and why it's missing when it isn't.
struct Vault {
    key: Option<[u8; 32]>,
    /// Set when the key couldn't be obtained (keychain trouble), as opposed to simply locked.
    problem: Option<String>,
    /// True while an old plaintext master.key is still the only copy of the key.
    weak: bool,
}

struct AppState {
    store: Mutex<Store>,
    vault: Mutex<Vault>,
    dir: PathBuf,
    running: Mutex<HashMap<u32, RunningView>>,
    /// Progress of a group / favourites launch while one is in flight.
    batch: Mutex<Option<BatchView>>,
}

#[derive(Serialize, Clone)]
#[serde(rename_all = "camelCase")]
struct BatchView {
    label: String,
    done: usize,
    total: usize,
    current: Option<String>,
}

/// Outcome of a group / favourites launch.
#[derive(Serialize, Default)]
struct BatchResult {
    launched: usize,
    already_running: usize,
    failures: Vec<String>,
}

#[derive(Serialize, Clone)]
#[serde(rename_all = "camelCase")]
struct RunningView {
    pid: u32,
    account_id: String,
    character_id: String,
    name: String,
}

#[derive(Serialize, Clone)]
#[serde(rename_all = "camelCase")]
struct AccountView {
    id: String,
    name: String,
    nickname: Option<String>,
    imported: bool,
    characters: Vec<Character>,
}

// What the UI sees: never tokens.
#[derive(Serialize, Clone)]
struct View {
    version: &'static str,
    settings: Settings,
    accounts: Vec<AccountView>,
    running: Vec<RunningView>,
    vault: VaultView,
    groups: Vec<LaunchGroup>,
    batch: Option<BatchView>,
    /// Whether windows can be positioned on this OS.
    positioning: bool,
}

#[derive(Serialize, Clone)]
#[serde(rename_all = "camelCase")]
struct VaultView {
    /// "ready", "locked" (master password needed) or "problem" (key unavailable).
    status: &'static str,
    mode: KeyMode,
    error: Option<String>,
    /// The key is still in an old plaintext file.
    weak: bool,
    autolock_minutes: u32,
    /// Whether there are saved credentials that would be lost by starting over.
    has_secrets: bool,
}

/// The encryption key, or an error when the app is locked / the key is unavailable.
fn key(st: &AppState) -> Result<[u8; 32], String> {
    let v = st.vault.lock().unwrap();
    v.key.ok_or_else(|| {
        if v.problem.is_some() { "The key for your saved accounts is unavailable.".to_string() } else { "MultiJag is locked. Unlock it first.".to_string() }
    })
}

fn view(st: &AppState) -> View {
    let store = st.store.lock().unwrap();
    let vault = st.vault.lock().unwrap();
    let status = if vault.key.is_some() { "ready" } else if vault.problem.is_some() { "problem" } else { "locked" };
    View {
        version: env!("CARGO_PKG_VERSION"),
        settings: store.settings.clone(),
        // Nothing about the accounts is shown while locked.
        accounts: if status != "ready" {
            vec![]
        } else {
            store
                .accounts
                .iter()
                .map(|a| AccountView { id: a.id.clone(), name: a.name.clone(), nickname: a.nickname.clone(), imported: a.imported, characters: a.characters.clone() })
                .collect()
        },
        running: st.running.lock().unwrap().values().cloned().collect(),
        groups: if status == "ready" { store.groups.clone() } else { vec![] },
        batch: st.batch.lock().unwrap().clone(),
        positioning: winpos::SUPPORTED,
        vault: VaultView {
            status,
            mode: store.security.mode,
            error: vault.problem.clone(),
            weak: vault.weak,
            autolock_minutes: store.security.autolock_minutes,
            has_secrets: has_secrets(&store),
        },
    }
}

fn emit(app: &AppHandle) {
    let st = app.state::<AppState>();
    let _ = app.emit("state", view(&st));
}

fn webview_dir(st: &AppState, partition: &str) -> PathBuf {
    st.dir.join("webviews").join(partition)
}

fn store_id(partition: &str) -> [u8; 16] {
    uuid::Uuid::parse_str(partition).map(|u| *u.as_bytes()).unwrap_or([0; 16])
}

fn remove_webview_data(st: &AppState, partition: &str) {
    let _ = fs::remove_dir_all(webview_dir(st, partition));
}

fn with_account<T>(st: &AppState, id: &str, f: impl FnOnce(&mut Account) -> T) -> Result<T, String> {
    let mut store = st.store.lock().unwrap();
    let acct = store.accounts.iter_mut().find(|a| a.id == id).ok_or("Unknown account")?;
    let out = f(acct);
    store.prune_group();
    store.save(&st.dir);
    Ok(out)
}

fn read_secrets(st: &AppState, id: &str) -> Result<Secrets, String> {
    let k = key(st)?;
    let store = st.store.lock().unwrap();
    let acct = store.accounts.iter().find(|a| a.id == id).ok_or("Unknown account")?;
    Ok(acct.secrets.as_deref().and_then(|b| unseal(&k, b)).unwrap_or_default())
}

fn write_secrets(st: &AppState, id: &str, secrets: &Secrets) -> Result<(), String> {
    let k = key(st)?;
    with_account(st, id, |a| a.secrets = Some(seal(&k, secrets)))
}

async fn ensure_tokens(app: &AppHandle, id: &str) -> Result<Secrets, String> {
    let st = app.state::<AppState>();
    let mut s = read_secrets(&st, id)?;
    let t = s.tokens.clone().ok_or("Account has no tokens; remove and re-add it")?;
    if jagex::now_ms() > t.expires_at - 60_000 {
        s.tokens = Some(jagex::refresh(&t).await?);
        write_secrets(&st, id, &s)?;
    }
    Ok(s)
}

async fn ensure_session(app: &AppHandle, id: &str) -> Result<String, String> {
    let st = app.state::<AppState>();
    if let Some(sid) = read_secrets(&st, id)?.session_id {
        if jagex::is_session_valid(&sid).await {
            return Ok(sid);
        }
    }
    let mut s = ensure_tokens(app, id).await?;
    let partition = with_account(&st, id, |a| a.partition.clone())?;
    let id_token = s.tokens.as_ref().map(|t| t.id_token.clone()).unwrap_or_default();
    let sid = jagex::create_game_session(app, webview_dir(&st, &partition), store_id(&partition), &id_token).await?;
    s.session_id = Some(sid.clone());
    write_secrets(&st, id, &s)?;
    Ok(sid)
}

#[tauri::command]
fn get_state(app: AppHandle) -> View {
    view(&app.state::<AppState>())
}

#[tauri::command]
async fn add_account(app: AppHandle) -> Result<(), String> {
    let st = app.state::<AppState>();
    // Fresh webview data per sign-in: separate cookies = separate simultaneous logins.
    let partition = uuid::Uuid::new_v4().to_string();
    let result = async {
        let tokens = jagex::login(&app, webview_dir(&st, &partition), store_id(&partition)).await?;
        let sub = jagex::decode_jwt(&tokens.id_token)?["sub"].as_str().ok_or("id_token has no sub")?.to_string();
        let name = jagex::get_account_name(&tokens).await;
        let secrets = Secrets { tokens: Some(tokens), session_id: None, ..Default::default() };
        {
            let k = key(&st)?;
            let mut store = st.store.lock().unwrap();
            let sealed = Some(seal(&k, &secrets));
            if let Some(existing) = store.accounts.iter_mut().find(|a| a.id == sub) {
                // Re-login of an already-added account: replace its tokens and webview data.
                remove_webview_data(&st, &existing.partition);
                existing.partition = partition.clone();
                existing.name = name;
                existing.secrets = sealed;
            } else {
                store.accounts.push(Account {
                    id: sub.clone(),
                    name,
                    partition: partition.clone(),
                    characters: vec![],
                    secrets: sealed,
                    imported: false,
                    nickname: None,
                    last_refreshed: None,
                });
            }
            store.save(&st.dir);
        }
        emit(&app);
        Ok::<_, String>(sub)
    }
    .await;

    match result {
        Ok(sub) => refresh_characters(app, sub).await,
        Err(e) => {
            let used = st.store.lock().unwrap().accounts.iter().any(|a| a.partition == partition);
            if !used {
                remove_webview_data(&st, &partition);
            }
            Err(e)
        }
    }
}

/// Replaces an account's character list with a fresh one from Jagex, keeping everything the user
/// set (order, hidden, favourite, nickname, launch options).
fn merge_characters(st: &AppState, id: &str, mut characters: Vec<Character>) -> Result<(), String> {
    with_account(st, id, |a| {
        // Keep the user's custom order; characters not seen before go last.
        let pos = |c: &Character| a.characters.iter().position(|o| o.account_id == c.account_id).unwrap_or(usize::MAX);
        characters.sort_by_key(pos);
        for c in &mut characters {
            c.hidden = a.characters.iter().any(|o| o.account_id == c.account_id && o.hidden);
            c.favorite = a.characters.iter().any(|o| o.account_id == c.account_id && o.favorite);
            c.nickname = a.characters.iter().find(|o| o.account_id == c.account_id).and_then(|o| o.nickname.clone());
            // Keep per-character launch options across refreshes.
            c.args = a.characters.iter().find(|o| o.account_id == c.account_id).map(|o| o.args.clone()).unwrap_or_default();
        }
        a.characters = characters;
        a.last_refreshed = Some(jagex::now_ms());
    })
}

#[tauri::command]
async fn refresh_characters(app: AppHandle, id: String) -> Result<(), String> {
    if with_account(&app.state::<AppState>(), &id, |a| a.imported)? {
        return Ok(()); // imported files describe exactly one character
    }
    let sid = ensure_session(&app, &id).await?;
    let characters = jagex::get_characters(&sid).await?;
    merge_characters(&app.state::<AppState>(), &id, characters)?;
    emit(&app);
    Ok(())
}

/// Characters (and so membership status) are re-read in the background when an account's last
/// refresh is older than this. A manual refresh (↻) counts too.
const AUTO_REFRESH_MAX_AGE_MS: i64 = 24 * 60 * 60 * 1000;
/// After a failed or skipped attempt on an account, leave it alone this long (in this run).
const AUTO_REFRESH_RETRY: std::time::Duration = std::time::Duration::from_secs(60 * 60);

/// True when an account has never been refreshed, or not within the last 24 hours.
fn refresh_due(last_refreshed: Option<i64>, now_ms: i64) -> bool {
    last_refreshed.map_or(true, |t| now_ms - t >= AUTO_REFRESH_MAX_AGE_MS || t > now_ms)
}

/// Quietly refreshes every non-imported account that is due. It never opens a sign-in window: an
/// account without a valid game session is skipped until the user refreshes it (or launches from
/// it) by hand. Accounts refreshed within the last 24 hours are left alone, with no network use.
async fn refresh_due_quiet(app: &AppHandle, attempted: &mut HashMap<String, std::time::Instant>) {
    let now = jagex::now_ms();
    let ids: Vec<String> = {
        let st = app.state::<AppState>();
        let store = st.store.lock().unwrap();
        store.accounts.iter().filter(|a| !a.imported && refresh_due(a.last_refreshed, now)).map(|a| a.id.clone()).collect()
    };
    let mut changed = false;
    for id in ids {
        if attempted.get(&id).is_some_and(|t| t.elapsed() < AUTO_REFRESH_RETRY) {
            continue;
        }
        attempted.insert(id.clone(), std::time::Instant::now());
        let st = app.state::<AppState>();
        if key(&st).is_err() {
            return; // locked meanwhile
        }
        let Some(sid) = read_secrets(&st, &id).ok().and_then(|s| s.session_id) else { continue };
        if !jagex::is_session_valid(&sid).await {
            continue;
        }
        if let Ok(characters) = jagex::get_characters(&sid).await {
            changed |= merge_characters(&st, &id, characters).is_ok(); // account may have been removed meanwhile
        }
    }
    if changed {
        emit(app);
    }
}

/// Checks once a minute (cheap and local) whether any account is due, only while unlocked.
fn start_auto_refresh(app: AppHandle) {
    tauri::async_runtime::spawn(async move {
        let mut attempted: HashMap<String, std::time::Instant> = HashMap::new();
        loop {
            tokio::time::sleep(std::time::Duration::from_secs(60)).await;
            if key(&app.state::<AppState>()).is_ok() {
                refresh_due_quiet(&app, &mut attempted).await;
            }
        }
    });
}

#[tauri::command]
fn remove_account(app: AppHandle, id: String) {
    let st = app.state::<AppState>();
    {
        let mut store = st.store.lock().unwrap();
        if let Some(pos) = store.accounts.iter().position(|a| a.id == id) {
            let acct = store.accounts.remove(pos);
            remove_webview_data(&st, &acct.partition);
            store.prune_group();
            store.save(&st.dir);
        }
    }
    emit(&app);
}

/// Play button: the character's own options, else the client's global options.
#[tauri::command]
async fn launch(app: AppHandle, id: String, character_id: String) -> Result<(), String> {
    launch_inner(&app, &id, &character_id, None, None).await.map(|_| ())
}

/// Starts one client. `args_override` (already resolved) replaces the normal character -> global
/// choice; `pos` asks for the window to be moved once it appears. Returns the process id.
async fn launch_inner(app: &AppHandle, id: &str, character_id: &str, args_override: Option<String>, pos: Option<WindowPos>) -> Result<u32, String> {
    let st = app.state::<AppState>();
    let (character, exe, extra_args) = {
        let store = st.store.lock().unwrap();
        let acct = store.accounts.iter().find(|a| a.id == id).ok_or("Unknown account")?;
        let character = acct
            .characters
            .iter()
            .find(|c| c.account_id == character_id)
            .cloned()
            .ok_or("Unknown character; try refreshing")?;
        let exe = store.settings.paths.get(&store.settings.client).cloned().unwrap_or_default();
        let client = &store.settings.client;
        let extra = args_override.unwrap_or_else(|| pick_args(character.args.get(client), store.settings.args.get(client)));
        (character, exe, split_args(&extra))
    };
    if exe.is_empty() || !Path::new(&exe).exists() {
        return Err(format!("Game client not found{}. Set it under Client paths.", if exe.is_empty() { String::new() } else { format!(": {exe}") }));
    }

    let (sid, cred_env) = if with_account(&st, id, |a| a.imported)? {
        // Imported characters carry a fixed session: use it while valid, never try to renew.
        let env = read_secrets(&st, id)?.imported.get(character_id).cloned().unwrap_or_default();
        let sid = env.get("JX_SESSION_ID").cloned().unwrap_or_default();
        if sid.is_empty() || !jagex::is_session_valid(&sid).await {
            return Err("This imported session has expired. Remove this character and import a fresh credentials.properties file.".into());
        }
        (sid, env)
    } else {
        (ensure_session(app, id).await?, HashMap::new())
    };
    let mut cmd = Command::new(&exe);
    cmd.args(&extra_args)
        .env("JX_SESSION_ID", sid)
        .env("JX_CHARACTER_ID", &character.account_id)
        .env_remove("JX_ACCESS_TOKEN")
        .env_remove("JX_REFRESH_TOKEN")
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null());
    match &character.display_name {
        Some(n) => cmd.env("JX_DISPLAY_NAME", n),
        None => cmd.env_remove("JX_DISPLAY_NAME"),
    };
    // Imported credentials: hand over exactly what the file contained (session, plus tokens if any).
    for (k, v) in &cred_env {
        cmd.env(k, v);
    }
    if let Some(dir) = Path::new(&exe).parent() {
        cmd.current_dir(dir);
    }
    let mut child = cmd.spawn().map_err(|e| format!("Could not start {exe}: {e}"))?;

    let pid = child.id();
    st.running.lock().unwrap().insert(
        pid,
        RunningView {
            pid,
            account_id: id.to_string(),
            character_id: character_id.to_string(),
            name: character.display_name.unwrap_or(character.account_id),
        },
    );
    emit(app);
    if let Some(p) = pos {
        winpos::place_when_ready(pid, p);
    }

    let app2 = app.clone();
    std::thread::spawn(move || {
        let _ = child.wait();
        app2.state::<AppState>().running.lock().unwrap().remove(&pid);
        emit(&app2);
    });
    Ok(pid)
}

// ---- group / batch launching ----

/// One planned start in a batch.
struct Planned {
    account_id: String,
    character_id: String,
    label: String,
    args: String,
    pos: Option<WindowPos>,
}

fn character_label(c: &Character) -> String {
    c.nickname.clone().or_else(|| c.display_name.clone()).unwrap_or_else(|| c.account_id.clone())
}

/// Group launch: member's group options, then the group's, then the character's own, then global.
fn plan_group(store: &Store, g: &LaunchGroup) -> Vec<Planned> {
    let client = &store.settings.client;
    g.members
        .iter()
        .filter_map(|m| {
            let c = store.accounts.iter().find(|a| a.id == m.account_id)?.characters.iter().find(|c| c.account_id == m.character_id)?;
            let args = first_nonblank(&[m.args.get(client), g.args.get(client), c.args.get(client), store.settings.args.get(client)]);
            Some(Planned { account_id: m.account_id.clone(), character_id: m.character_id.clone(), label: character_label(c), args, pos: m.pos })
        })
        .collect()
}

/// Favourites launch: every starred character in list order, with its normal (Play button) options.
fn plan_favourites(store: &Store) -> Vec<Planned> {
    let client = &store.settings.client;
    store
        .accounts
        .iter()
        .flat_map(|a| a.characters.iter().filter(|c| c.favorite).map(move |c| (a, c)))
        .map(|(a, c)| Planned {
            account_id: a.id.clone(),
            character_id: c.account_id.clone(),
            label: character_label(c),
            args: pick_args(c.args.get(client), store.settings.args.get(client)),
            pos: None,
        })
        .collect()
}

/// Starts the plan one by one, pausing between members. A failure never stops the rest; all
/// failures are collected, shown in a dialog and returned to the UI.
async fn run_batch(app: &AppHandle, label: &str, plan: Vec<Planned>, delay_secs: u32) -> Result<BatchResult, String> {
    use tauri_plugin_dialog::{DialogExt, MessageDialogKind};
    let st = app.state::<AppState>();
    key(&st)?; // locked: refuse
    if plan.is_empty() {
        return Err(format!("{label} has nobody to launch."));
    }
    {
        let mut b = st.batch.lock().unwrap();
        if b.is_some() {
            return Err("A group launch is already in progress.".into());
        }
        *b = Some(BatchView { label: label.to_string(), done: 0, total: plan.len(), current: None });
    }
    emit(app);

    let mut result = BatchResult::default();
    let total = plan.len();
    for (i, p) in plan.into_iter().enumerate() {
        let running = st.running.lock().unwrap().values().any(|r| r.character_id == p.character_id);
        if let Some(b) = st.batch.lock().unwrap().as_mut() {
            b.current = Some(p.label.clone());
        }
        emit(app);
        if running {
            result.already_running += 1;
        } else {
            match launch_inner(app, &p.account_id, &p.character_id, Some(p.args), p.pos).await {
                Ok(_) => result.launched += 1,
                Err(e) => result.failures.push(format!("{}: {e}", p.label)),
            }
        }
        if let Some(b) = st.batch.lock().unwrap().as_mut() {
            b.done = i + 1;
        }
        emit(app);
        if i + 1 < total && delay_secs > 0 {
            tokio::time::sleep(std::time::Duration::from_secs(delay_secs as u64)).await;
        }
    }
    *st.batch.lock().unwrap() = None;
    emit(app);

    if !result.failures.is_empty() {
        app.dialog()
            .message(format!(
                "{label}: started {} of {total}. The rest carried on, but these failed:\n\n{}",
                result.launched,
                result.failures.iter().map(|f| format!("  \u{2022} {f}")).collect::<Vec<_>>().join("\n")
            ))
            .title("Some clients didn't start")
            .kind(MessageDialogKind::Warning)
            .show(|_| {});
    }
    Ok(result)
}

#[tauri::command]
async fn launch_group(app: AppHandle, id: String) -> Result<BatchResult, String> {
    let (plan, name, delay) = {
        let st = app.state::<AppState>();
        let store = st.store.lock().unwrap();
        let g = store.groups.iter().find(|g| g.id == id).ok_or("That group no longer exists.")?;
        (plan_group(&store, g), g.name.clone(), g.delay_secs)
    };
    run_batch(&app, &name, plan, delay).await
}

#[tauri::command]
async fn launch_favourites(app: AppHandle) -> Result<BatchResult, String> {
    let (plan, delay) = {
        let st = app.state::<AppState>();
        let store = st.store.lock().unwrap();
        (plan_favourites(&store), FAVOURITES_DELAY_SECS)
    };
    run_batch(&app, "Favourites", plan, delay).await
}

/// Pause between favourites when using "Launch all".
const FAVOURITES_DELAY_SECS: u32 = 3;
const MAX_GROUPS: usize = 30;

/// Creates (empty id) or updates a group with what the editor sent (tidied up first).
#[tauri::command]
fn save_group(app: AppHandle, group: LaunchGroup) -> Result<(), String> {
    let st = app.state::<AppState>();
    key(&st)?;
    {
        let mut store = st.store.lock().unwrap();
        let mut g = group.sanitize();
        match store.groups.iter().position(|x| !g.id.is_empty() && x.id == g.id) {
            Some(i) => store.groups[i] = g,
            None => {
                if store.groups.len() >= MAX_GROUPS {
                    return Err(format!("You can have at most {MAX_GROUPS} groups."));
                }
                g.id = uuid::Uuid::new_v4().to_string();
                store.groups.push(g);
            }
        }
        store.prune_group();
        store.save(&st.dir);
    }
    emit(&app);
    Ok(())
}

#[tauri::command]
fn delete_group(app: AppHandle, id: String) -> Result<(), String> {
    let st = app.state::<AppState>();
    key(&st)?;
    {
        let mut store = st.store.lock().unwrap();
        store.groups.retain(|g| g.id != id);
        store.save(&st.dir);
    }
    emit(&app);
    Ok(())
}

#[tauri::command]
fn reorder_groups(app: AppHandle, ids: Vec<String>) -> Result<(), String> {
    let st = app.state::<AppState>();
    key(&st)?;
    {
        let mut store = st.store.lock().unwrap();
        store.groups.sort_by_key(|g| ids.iter().position(|i| *i == g.id).unwrap_or(usize::MAX));
        store.save(&st.dir);
    }
    emit(&app);
    Ok(())
}

/// Reads where a running client's window currently is (Windows only).
#[tauri::command]
fn capture_window_pos(app: AppHandle, character_id: String) -> Result<WindowPos, String> {
    let st = app.state::<AppState>();
    let pid = st
        .running
        .lock()
        .unwrap()
        .values()
        .find(|r| r.character_id == character_id)
        .map(|r| r.pid)
        .ok_or("That character isn't running. Launch it first, move its window, then capture.")?;
    winpos::capture(pid)
}

#[tauri::command]
fn reorder_accounts(app: AppHandle, ids: Vec<String>) {
    let st = app.state::<AppState>();
    {
        let mut store = st.store.lock().unwrap();
        store.accounts.sort_by_key(|a| ids.iter().position(|i| *i == a.id).unwrap_or(usize::MAX));
        store.save(&st.dir);
    }
    emit(&app);
}

#[tauri::command]
fn reorder_characters(app: AppHandle, id: String, ids: Vec<String>) -> Result<(), String> {
    let st = app.state::<AppState>();
    with_account(&st, &id, |a| {
        a.characters.sort_by_key(|c| ids.iter().position(|i| *i == c.account_id).unwrap_or(usize::MAX));
    })?;
    emit(&app);
    Ok(())
}

#[tauri::command]
fn set_hidden(app: AppHandle, id: String, character_id: String, hidden: bool) -> Result<(), String> {
    let st = app.state::<AppState>();
    with_account(&st, &id, |a| {
        if let Some(c) = a.characters.iter_mut().find(|c| c.account_id == character_id) {
            c.hidden = hidden;
        }
    })?;
    emit(&app);
    Ok(())
}

/// Trims a nickname and caps it at 40 characters; blank means "no nickname".
fn clean_nickname(s: &str) -> Option<String> {
    let t = s.trim();
    if t.is_empty() { None } else { Some(t.chars().take(40).collect()) }
}

#[tauri::command]
fn set_character_nickname(app: AppHandle, id: String, character_id: String, nickname: String) -> Result<(), String> {
    let st = app.state::<AppState>();
    with_account(&st, &id, |a| {
        if let Some(c) = a.characters.iter_mut().find(|c| c.account_id == character_id) {
            c.nickname = clean_nickname(&nickname);
        }
    })?;
    emit(&app);
    Ok(())
}

#[tauri::command]
fn set_account_nickname(app: AppHandle, id: String, nickname: String) -> Result<(), String> {
    let st = app.state::<AppState>();
    with_account(&st, &id, |a| a.nickname = clean_nickname(&nickname))?;
    emit(&app);
    Ok(())
}

#[tauri::command]
fn set_favorite(app: AppHandle, id: String, character_id: String, favorite: bool) -> Result<(), String> {
    let st = app.state::<AppState>();
    with_account(&st, &id, |a| {
        if let Some(c) = a.characters.iter_mut().find(|c| c.account_id == character_id) {
            c.favorite = favorite;
        }
    })?;
    emit(&app);
    Ok(())
}

fn parse_version(v: &str) -> Vec<u64> {
    v.trim_start_matches(['v', 'V']).split(['.', '-', '+']).map_while(|p| p.parse().ok()).collect()
}

#[tauri::command]
async fn check_update() -> Result<UpdateInfo, String> {
    let res = reqwest::Client::new()
        .get(format!("https://api.github.com/repos/{REPO}/releases/latest"))
        .header("User-Agent", "MultiJag")
        .header("Accept", "application/vnd.github+json")
        .send()
        .await
        .map_err(|e| format!("Could not reach GitHub: {e}"))?;
    if res.status() == reqwest::StatusCode::NOT_FOUND {
        return Err("No published release found yet (or the repository is private)".into());
    }
    if !res.status().is_success() {
        return Err(format!("GitHub returned HTTP {}", res.status()));
    }
    let body: serde_json::Value = res.json().await.map_err(|e| e.to_string())?;
    let latest = body["tag_name"].as_str().ok_or("Release has no tag")?.to_string();
    let current = env!("CARGO_PKG_VERSION").to_string();
    Ok(UpdateInfo {
        available: parse_version(&latest) > parse_version(&current),
        url: body["html_url"].as_str().unwrap_or_default().to_string(),
        latest,
        current,
    })
}

#[tauri::command]
fn open_link(app: AppHandle, url: String) -> Result<(), String> {
    use tauri_plugin_opener::OpenerExt;
    // Only ever open our own repo and Jagex's account / legal pages.
    let allowed = [
        format!("https://github.com/{REPO}/"),
        "https://account.jagex.com/".to_string(),
        "https://legal.jagex.com/".to_string(),
    ];
    let lower = url.to_ascii_lowercase();
    if !allowed.iter().any(|p| lower.starts_with(&p.to_ascii_lowercase())) {
        return Err("Refusing to open an unexpected link".into());
    }
    app.opener().open_url(url, None::<&str>).map_err(|e| e.to_string())
}

#[tauri::command]
fn set_client(app: AppHandle, client: String) {
    if !store::CLIENTS.contains(&client.as_str()) {
        return;
    }
    let st = app.state::<AppState>();
    {
        let mut store = st.store.lock().unwrap();
        store.settings.client = client;
        store.save(&st.dir);
    }
    emit(&app);
}

/// Splits a launch-options string into arguments: whitespace separated, with "double" or
/// 'single' quotes grouping words that contain spaces (e.g. --profile "My Profile").
fn split_args(s: &str) -> Vec<String> {
    let mut out = Vec::new();
    let mut cur = String::new();
    let mut quote: Option<char> = None;
    let mut started = false;
    for c in s.chars() {
        match quote {
            Some(q) if c == q => quote = None,
            Some(_) => cur.push(c),
            None if c == '"' || c == '\'' => {
                quote = Some(c);
                started = true;
            }
            None if c.is_whitespace() => {
                if started {
                    out.push(std::mem::take(&mut cur));
                    started = false;
                }
            }
            None => {
                cur.push(c);
                started = true;
            }
        }
    }
    if started {
        out.push(cur);
    }
    out
}

/// A character's own options win when set (non-blank); otherwise the client's global options.
fn pick_args(own: Option<&String>, global: Option<&String>) -> String {
    own.filter(|s| !s.trim().is_empty()).or(global).cloned().unwrap_or_default()
}

/// Values we keep from a RuneLite credentials.properties file.
struct ImportedCreds {
    character_id: String,
    display_name: Option<String>,
    env: HashMap<String, String>,
}

/// Parses a Java .properties-style credentials file (`KEY=VALUE`, `#` comments). Only the JX_*
/// keys RuneLite uses are read, and blank values are dropped.
fn parse_credentials(text: &str) -> Result<ImportedCreds, String> {
    let mut map = HashMap::new();
    for line in text.lines() {
        let line = line.trim();
        if line.is_empty() || line.starts_with('#') || line.starts_with('!') {
            continue;
        }
        if let Some((k, v)) = line.split_once('=') {
            map.insert(k.trim().to_string(), v.trim().to_string());
        }
    }
    let session = map.get("JX_SESSION_ID").filter(|v| !v.is_empty()).ok_or("missing JX_SESSION_ID")?.clone();
    let character_id = map.get("JX_CHARACTER_ID").filter(|v| !v.is_empty()).ok_or("missing JX_CHARACTER_ID")?.clone();
    let display_name = map.get("JX_DISPLAY_NAME").filter(|v| !v.is_empty()).cloned();
    let mut env = HashMap::from([("JX_SESSION_ID".to_string(), session)]);
    for k in ["JX_ACCESS_TOKEN", "JX_REFRESH_TOKEN"] {
        if let Some(v) = map.get(k).filter(|v| !v.is_empty()) {
            env.insert(k.to_string(), v.clone());
        }
    }
    Ok(ImportedCreds { character_id, display_name, env })
}

const IMPORTED_ID: &str = "imported";

/// Adds characters to the single "Imported credentials" group (creating it if needed). Each
/// character's JX_* values are kept in the group's encrypted secrets. Re-importing a character
/// swaps in the fresh session but keeps its hidden/favourite flags and launch options.
fn add_imported(store: &mut Store, key: &[u8; 32], items: Vec<(Character, HashMap<String, String>)>) {
    let pos = match store.accounts.iter().position(|a| a.id == IMPORTED_ID) {
        Some(p) => p,
        None => {
            store.accounts.push(Account {
                id: IMPORTED_ID.into(),
                name: "Imported credentials".into(),
                partition: String::new(),
                characters: vec![],
                secrets: None,
                imported: true,
                nickname: None,
                last_refreshed: None,
            });
            store.accounts.len() - 1
        }
    };
    let acct = &mut store.accounts[pos];
    let mut secrets = acct.secrets.as_deref().and_then(|b| unseal(key, b)).unwrap_or_default();
    for (ch, env) in items {
        secrets.imported.insert(ch.account_id.clone(), env);
        match acct.characters.iter_mut().find(|c| c.account_id == ch.account_id) {
            Some(existing) => {
                if ch.display_name.is_some() {
                    existing.display_name = ch.display_name;
                }
            }
            None => acct.characters.push(ch),
        }
    }
    acct.secrets = Some(seal(key, &secrets));
}

/// Folds the old one-account-per-file imports (id `cred-…`) into the single group.
/// Returns true if anything changed. Accounts that can't be decrypted are left alone.
fn migrate_legacy_imported(store: &mut Store, key: &[u8; 32]) -> bool {
    let mut items = Vec::new();
    let mut migrated = Vec::new();
    for a in store.accounts.iter().filter(|a| a.imported && a.id != IMPORTED_ID) {
        let Some(secrets) = a.secrets.as_deref().and_then(|b| unseal(key, b)) else { continue };
        if secrets.cred_env.is_empty() {
            continue;
        }
        for c in &a.characters {
            items.push((c.clone(), secrets.cred_env.clone()));
        }
        migrated.push(a.id.clone());
    }
    if migrated.is_empty() {
        return false;
    }
    store.accounts.retain(|a| !migrated.contains(&a.id));
    add_imported(store, key, items);
    true
}

#[tauri::command]
fn remove_imported_character(app: AppHandle, character_id: String) -> Result<(), String> {
    let st = app.state::<AppState>();
    let k = key(&st)?;
    {
        let mut store = st.store.lock().unwrap();
        if let Some(pos) = store.accounts.iter().position(|a| a.id == IMPORTED_ID) {
            let acct = &mut store.accounts[pos];
            acct.characters.retain(|c| c.account_id != character_id);
            if acct.characters.is_empty() {
                store.accounts.remove(pos);
            } else {
                let mut secrets = acct.secrets.as_deref().and_then(|b| unseal(&k, b)).unwrap_or_default();
                secrets.imported.remove(&character_id);
                acct.secrets = Some(seal(&k, &secrets));
            }
            store.prune_group();
            store.save(&st.dir);
        }
    }
    emit(&app);
    Ok(())
}

/// Overwrites a file with zeros, then deletes it. Best effort only: SSDs and backups may keep
/// copies, which is why the UI says so.
fn shred_file(path: &Path) -> std::io::Result<()> {
    use std::io::Write;
    let len = fs::metadata(path)?.len();
    {
        let mut f = fs::OpenOptions::new().write(true).open(path)?;
        let zeros = vec![0u8; 8192];
        let mut left = len;
        while left > 0 {
            let n = left.min(zeros.len() as u64) as usize;
            f.write_all(&zeros[..n])?;
            left -= n as u64;
        }
        f.sync_all()?;
    }
    fs::remove_file(path)
}

#[tauri::command]
async fn import_credentials(app: AppHandle) -> Result<(), String> {
    use tauri_plugin_dialog::{DialogExt, MessageDialogButtons, MessageDialogKind};
    let st = app.state::<AppState>();
    let k = key(&st)?; // fail before the file picker if locked
    let (tx, rx) = tokio::sync::oneshot::channel();
    app.dialog().file().set_title("Select credentials.properties file(s) to import").pick_files(move |p| {
        let _ = tx.send(p);
    });
    let Some(picked) = rx.await.map_err(|e| e.to_string())? else { return Ok(()) };

    let mut failures = Vec::new();
    let mut imported: Vec<(PathBuf, String)> = Vec::new();
    for fp in picked {
        let path = fp.into_path().map_err(|e| e.to_string())?;
        let file = path.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default();
        let parsed = match fs::metadata(&path) {
            Ok(m) if m.len() > 64 * 1024 => Err("file is too large to be a credentials file".to_string()),
            Ok(_) => fs::read_to_string(&path).map_err(|e| e.to_string()).and_then(|t| parse_credentials(&t)),
            Err(e) => Err(e.to_string()),
        };
        match parsed {
            Err(e) => failures.push(format!("{file}: {e}")),
            Ok(c) => {
                let character = Character {
                    account_id: c.character_id,
                    display_name: c.display_name,
                    hidden: false,
                    favorite: false,
                    nickname: None,
                    args: HashMap::new(),
                    extra: Default::default(),
                };
                let mut store = st.store.lock().unwrap();
                add_imported(&mut store, &k, vec![(character, c.env)]);
                store.save(&st.dir);
                imported.push((path, file));
            }
        }
    }
    emit(&app);

    // The originals still hold the session in plain text: offer to remove them.
    if !imported.is_empty() {
        let names = imported.iter().map(|(_, n)| format!("  \u{2022} {n}")).collect::<Vec<_>>().join("\n");
        let (tx, rx) = tokio::sync::oneshot::channel();
        app.dialog()
            .message(format!(
                "Imported {} file(s). The original file(s) still contain the login session in plain text, readable by any program on this PC.\n\nDelete the original file(s) now?\n\n{names}\n\nThe files are overwritten before deletion, but on an SSD or with backups, copies may remain.",
                imported.len()
            ))
            .title("Delete the plaintext originals?")
            .kind(MessageDialogKind::Warning)
            .buttons(MessageDialogButtons::OkCancelCustom("Delete originals".into(), "Keep them".into()))
            .show(move |yes| {
                let _ = tx.send(yes);
            });
        if rx.await.unwrap_or(false) {
            for (path, name) in &imported {
                if let Err(e) = shred_file(path) {
                    failures.push(format!("{name}: could not delete ({e})"));
                }
            }
        }
    }
    if failures.is_empty() { Ok(()) } else { Err(format!("Could not import: {}", failures.join("; "))) }
}

// ---- master password, lock, key recovery ----

fn set_vault(st: &AppState, key: Option<[u8; 32]>, problem: Option<String>, weak: bool) {
    let mut v = st.vault.lock().unwrap();
    *v = Vault { key, problem, weak };
}

/// Re-runs the key lookup (after the user fixed the keychain, or reset everything).
fn reopen(st: &AppState) {
    let opened = {
        let store = st.store.lock().unwrap();
        open_vault(&st.dir, &store)
    };
    match opened {
        Opened::Ready { key, weak } => {
            let mut store = st.store.lock().unwrap();
            if store.security.check.is_none() {
                store.security.check = Some(make_check(&key));
                store.save(&st.dir);
            }
            drop(store);
            set_vault(st, Some(key), None, weak);
        }
        Opened::Locked => set_vault(st, None, None, false),
        Opened::Problem(m) => set_vault(st, None, Some(m), false),
    }
}

#[tauri::command]
fn retry_vault(app: AppHandle) {
    reopen(&app.state::<AppState>());
    emit(&app);
}

#[tauri::command]
async fn unlock(app: AppHandle, password: String) -> Result<(), String> {
    let st = app.state::<AppState>();
    if st.vault.lock().unwrap().key.is_some() {
        return Ok(());
    }
    let sec = st.store.lock().unwrap().security.clone();
    if sec.mode != KeyMode::Password {
        return Err("No master password is set".into());
    }
    let result = tauri::async_runtime::spawn_blocking(move || password_key(&sec, &password)).await.map_err(|e| e.to_string())?;
    match result {
        Ok(k) => {
            set_vault(&st, Some(k), None, false);
            emit(&app);
            Ok(())
        }
        Err(e) => {
            tokio::time::sleep(std::time::Duration::from_secs(1)).await; // slows guessing
            Err(e)
        }
    }
}

#[tauri::command]
fn lock(app: AppHandle) -> Result<(), String> {
    let st = app.state::<AppState>();
    if st.store.lock().unwrap().security.mode != KeyMode::Password {
        return Err("There is no master password to lock with".into());
    }
    set_vault(&st, None, None, false);
    emit(&app);
    Ok(())
}

/// Sets or changes the master password. `current` is required when one is already set.
#[tauri::command]
async fn set_master_password(app: AppHandle, current: Option<String>, new_password: String) -> Result<(), String> {
    let st = app.state::<AppState>();
    if new_password.chars().count() < MIN_PASSWORD_LEN {
        return Err(format!("Use at least {MIN_PASSWORD_LEN} characters"));
    }
    let (sec, any_secrets) = {
        let store = st.store.lock().unwrap();
        (store.security.clone(), has_secrets(&store))
    };
    let old_key: Option<[u8; 32]> = if sec.mode == KeyMode::Password {
        let cur = current.ok_or("Enter your current password")?;
        let sec2 = sec.clone();
        Some(tauri::async_runtime::spawn_blocking(move || password_key(&sec2, &cur)).await.map_err(|e| e.to_string())??)
    } else {
        st.vault.lock().unwrap().key
    };
    if old_key.is_none() && any_secrets {
        return Err("Your saved accounts can't be read right now, so they can't be moved to a password.".into());
    }
    let salt = new_salt();
    let new_key = tauri::async_runtime::spawn_blocking(move || derive_key(&new_password, &salt)).await.map_err(|e| e.to_string())??;
    {
        let mut store = st.store.lock().unwrap();
        let backup_sec = store.security.clone();
        let backup_secrets: Vec<Option<String>> = store.accounts.iter().map(|a| a.secrets.clone()).collect();
        rekey(&mut store, old_key.as_ref(), &new_key)?;
        let minutes = if sec.mode == KeyMode::Keychain && sec.autolock_minutes == 0 { 15 } else { sec.autolock_minutes };
        store.security = Security { mode: KeyMode::Password, salt: Some(b64(&salt)), check: Some(make_check(&new_key)), autolock_minutes: minutes };
        if let Err(e) = store.try_save(&st.dir) {
            store.security = backup_sec;
            for (a, b) in store.accounts.iter_mut().zip(backup_secrets) {
                a.secrets = b;
            }
            return Err(format!("Could not save: {e}"));
        }
    }
    set_vault(&st, Some(new_key), None, false);
    keychain_delete(); // the old key must not linger in the keychain
    remove_legacy_key(&st.dir);
    emit(&app);
    Ok(())
}

/// Goes back to keychain protection. Needs the current password.
#[tauri::command]
async fn remove_master_password(app: AppHandle, current: String) -> Result<(), String> {
    let st = app.state::<AppState>();
    let sec = st.store.lock().unwrap().security.clone();
    if sec.mode != KeyMode::Password {
        return Err("No master password is set".into());
    }
    let old_key = tauri::async_runtime::spawn_blocking(move || password_key(&sec, &current)).await.map_err(|e| e.to_string())??;
    let new_key = random_key();
    keychain_write(&new_key).map_err(|e| format!("The system keychain can't be used ({e}), so the password was left on."))?;
    {
        let mut store = st.store.lock().unwrap();
        let backup_sec = store.security.clone();
        let backup_secrets: Vec<Option<String>> = store.accounts.iter().map(|a| a.secrets.clone()).collect();
        rekey(&mut store, Some(&old_key), &new_key)?;
        store.security = Security { mode: KeyMode::Keychain, salt: None, check: Some(make_check(&new_key)), autolock_minutes: 0 };
        if let Err(e) = store.try_save(&st.dir) {
            store.security = backup_sec;
            for (a, b) in store.accounts.iter_mut().zip(backup_secrets) {
                a.secrets = b;
            }
            return Err(format!("Could not save: {e}"));
        }
    }
    set_vault(&st, Some(new_key), None, false);
    emit(&app);
    Ok(())
}

#[tauri::command]
fn set_autolock(app: AppHandle, minutes: u32) -> Result<(), String> {
    let st = app.state::<AppState>();
    {
        let mut store = st.store.lock().unwrap();
        if store.security.mode != KeyMode::Password {
            return Err("Auto-lock needs a master password".into());
        }
        store.security.autolock_minutes = minutes.min(24 * 60);
        store.save(&st.dir);
    }
    emit(&app);
    Ok(())
}

/// Last resort when the key can't be recovered: forget every saved account and start clean.
#[tauri::command]
fn reset_credentials(app: AppHandle) -> Result<(), String> {
    let st = app.state::<AppState>();
    if st.vault.lock().unwrap().key.is_some() {
        return Err("Only available when the key is unavailable".into());
    }
    {
        let mut store = st.store.lock().unwrap();
        for a in &store.accounts {
            remove_webview_data(&st, &a.partition);
        }
        store.accounts.clear();
        store.security = Security::default();
        store.try_save(&st.dir).map_err(|e| e.to_string())?;
    }
    keychain_delete();
    remove_legacy_key(&st.dir);
    reopen(&st);
    emit(&app);
    Ok(())
}

#[tauri::command]
fn set_character_args(app: AppHandle, id: String, character_id: String, client: String, args: String) -> Result<(), String> {
    let st = app.state::<AppState>();
    with_account(&st, &id, |a| {
        if let Some(c) = a.characters.iter_mut().find(|c| c.account_id == character_id) {
            let args = args.trim().to_string();
            if args.is_empty() {
                c.args.remove(&client);
            } else {
                c.args.insert(client, args);
            }
        }
    })?;
    emit(&app);
    Ok(())
}

#[tauri::command]
fn set_args(app: AppHandle, client: String, args: String) {
    if !store::CLIENTS.contains(&client.as_str()) {
        return;
    }
    let st = app.state::<AppState>();
    {
        let mut store = st.store.lock().unwrap();
        store.settings.args.insert(client, args.trim().to_string());
        store.save(&st.dir);
    }
    emit(&app);
}

#[tauri::command]
async fn browse_client(app: AppHandle, client: String) -> Result<(), String> {
    use tauri_plugin_dialog::DialogExt;
    if !store::CLIENTS.contains(&client.as_str()) {
        return Err("Unknown client".into());
    }
    let (tx, rx) = tokio::sync::oneshot::channel();
    app.dialog().file().set_title("Select the game client executable").pick_file(move |p| {
        let _ = tx.send(p);
    });
    if let Some(picked) = rx.await.map_err(|e| e.to_string())? {
        let path = picked.into_path().map_err(|e| e.to_string())?;
        let st = app.state::<AppState>();
        {
            let mut store = st.store.lock().unwrap();
            store.settings.paths.insert(client, path.to_string_lossy().into_owned());
            store.save(&st.dir);
        }
        emit(&app);
    }
    Ok(())
}

// Debug builds only: MULTIJAG_CAPTURE_TEST=http://127.0.0.1:PORT runs the redirect-capture
// logic against a local fake server (/302jagex, /jsjagex, /302local) and exits.
#[cfg(debug_assertions)]
fn capture_selftest(app: AppHandle, base: String) {
    tauri::async_runtime::spawn(async move {
        let cases = [("/302jagex", 0), ("/jsjagex", 0), ("/302local", 1)];
        let preds = jagex::selftest_predicates();
        let dir = std::env::temp_dir().join("multijag-capture-test");
        for (path, p) in cases {
            let url = url::Url::parse(&format!("{base}{path}")).unwrap();
            let r = jagex::capture_redirect(&app, dir.clone(), [7; 16], url, "test", preds[p].1).await;
            println!("RESULT {path} -> {r:?}");
        }
        app.exit(0);
    });
}

fn main() {
    tauri::Builder::default()
        .plugin(tauri_plugin_dialog::init())
        .plugin(tauri_plugin_opener::init())
        .setup(|app| {
            let dir = app.path().app_data_dir()?;
            fs::create_dir_all(&dir)?;
            let mut store = Store::load(&dir);
            let (key, problem, weak) = match open_vault(&dir, &store) {
                Opened::Ready { key, weak } => (Some(key), None, weak),
                Opened::Locked => (None, None, false),
                Opened::Problem(m) => (None, Some(m), false),
            };
            if let Some(k) = &key {
                let mut changed = migrate_legacy_imported(&mut store, k);
                if store.security.check.is_none() {
                    store.security.check = Some(make_check(k));
                    changed = true;
                }
                if changed {
                    store.save(&dir);
                }
            }
            app.manage(AppState {
                vault: Mutex::new(Vault { key, problem, weak }),
                store: Mutex::new(store),
                dir,
                running: Mutex::new(HashMap::new()),
                batch: Mutex::new(None),
            });
            start_auto_refresh(app.handle().clone());
            #[cfg(debug_assertions)]
            if let Ok(base) = std::env::var("MULTIJAG_CAPTURE_TEST") {
                capture_selftest(app.handle().clone(), base);
            }
            Ok(())
        })
        .invoke_handler(tauri::generate_handler![
            get_state,
            add_account,
            remove_account,
            refresh_characters,
            launch,
            launch_group,
            launch_favourites,
            save_group,
            delete_group,
            reorder_groups,
            capture_window_pos,
            reorder_accounts,
            reorder_characters,
            set_hidden,
            set_favorite,
            set_character_nickname,
            set_account_nickname,
            check_update,
            open_link,
            set_client,
            set_args,
            import_credentials,
            remove_imported_character,
            retry_vault,
            unlock,
            lock,
            set_master_password,
            remove_master_password,
            set_autolock,
            reset_credentials,
            set_character_args,
            browse_client
        ])
        .run(tauri::generate_context!())
        .expect("error while running MultiJag");
}

#[cfg(test)]
mod tests {
    use super::{plan_favourites, plan_group, clean_nickname, add_imported, migrate_legacy_imported, parse_credentials, pick_args, split_args};
    use crate::jagex::Character;
    use crate::store::{seal, unseal, Account, Secrets, Settings, Store};
    use std::collections::HashMap;

    fn chr(id: &str, name: &str) -> Character {
        Character { account_id: id.into(), display_name: Some(name.into()), hidden: false, favorite: false, nickname: None, args: HashMap::new(), extra: Default::default() }
    }
    fn env(sid: &str) -> HashMap<String, String> {
        HashMap::from([("JX_SESSION_ID".to_string(), sid.to_string())])
    }
    fn empty_store() -> Store {
        Store { settings: Settings { client: "runelite".into(), paths: HashMap::new(), args: HashMap::new() }, accounts: vec![], security: Security::default(), groups: vec![] }
    }

    use crate::store::{decide, derive_key, key_matches, make_check, password_key, rekey, Decision, KeyMode, Security};

    fn store_with_secret(key: &[u8; 32]) -> Store {
        let mut st = empty_store();
        let secrets = Secrets { cred_env: env("s"), ..Default::default() };
        st.accounts.push(Account { id: "a".into(), name: "a".into(), partition: String::new(), characters: vec![], secrets: Some(seal(key, &secrets)), imported: false, nickname: None, last_refreshed: None });
        st
    }

    // --- the fail-closed key rules (the bug: a keychain hiccup used to create a new plaintext key) ---

    #[test]
    fn keychain_error_never_creates_a_key() {
        let key = [1u8; 32];
        let st = store_with_secret(&key);
        assert!(matches!(decide(Err("boom".into()), None, &st), Decision::Problem(_)));
        // even with nothing saved yet, a broken keychain is a problem, not a license to improvise
        assert!(matches!(decide(Err("boom".into()), None, &empty_store()), Decision::Problem(_)));
    }

    #[test]
    fn missing_key_with_data_is_a_problem_not_a_new_key() {
        let st = store_with_secret(&[1u8; 32]);
        assert!(matches!(decide(Ok(None), None, &st), Decision::Problem(_)));
    }

    #[test]
    fn fresh_install_may_create_a_key() {
        assert!(matches!(decide(Ok(None), None, &empty_store()), Decision::Fresh));
    }

    #[test]
    fn matching_keychain_key_is_used_and_mismatch_is_a_problem() {
        let key = [1u8; 32];
        let st = store_with_secret(&key);
        assert!(matches!(decide(Ok(Some(key)), None, &st), Decision::Keychain(_)));
        assert!(matches!(decide(Ok(Some([2u8; 32])), None, &st), Decision::Problem(_)));
    }

    #[test]
    fn legacy_master_key_file_is_honoured_only_if_it_matches() {
        let key = [1u8; 32];
        let st = store_with_secret(&key);
        assert!(matches!(decide(Ok(None), Some(key), &st), Decision::Legacy { migrate: true, .. }));
        assert!(matches!(decide(Err("x".into()), Some(key), &st), Decision::Legacy { migrate: false, .. }));
        assert!(matches!(decide(Ok(None), Some([9u8; 32]), &st), Decision::Problem(_)));
    }

    #[test]
    fn nicknames_are_trimmed_and_capped() {
        assert_eq!(clean_nickname("  Main  ").as_deref(), Some("Main"));
        assert_eq!(clean_nickname("   "), None);
        assert_eq!(clean_nickname(""), None);
        assert_eq!(clean_nickname(&"x".repeat(100)).unwrap().chars().count(), 40);
        assert_eq!(clean_nickname("Ünï😀").as_deref(), Some("Ünï😀")); // counts characters, not bytes
    }

    // --- master password ---

    #[test]
    fn password_derivation_and_check() {
        let salt = [7u8; 16];
        let key = derive_key("correct horse", &salt).unwrap();
        assert_eq!(key, derive_key("correct horse", &salt).unwrap());
        assert_ne!(key, derive_key("correct horsf", &salt).unwrap());
        let sec = Security { mode: KeyMode::Password, salt: Some(crate::store::b64(&salt)), check: Some(make_check(&key)), autolock_minutes: 15 };
        assert_eq!(password_key(&sec, "correct horse").unwrap(), key);
        assert_eq!(password_key(&sec, "wrong").unwrap_err(), "Wrong password");
    }

    #[test]
    fn rekey_moves_data_and_is_all_or_nothing() {
        let (old, new) = ([1u8; 32], [2u8; 32]);
        let mut st = store_with_secret(&old);
        assert!(key_matches(&st, &old) && !key_matches(&st, &new));
        rekey(&mut st, Some(&old), &new).unwrap();
        assert!(key_matches(&st, &new) && !key_matches(&st, &old));

        // a wrong old key must leave everything untouched
        let before = st.accounts[0].secrets.clone();
        assert!(rekey(&mut st, Some(&[9u8; 32]), &[3u8; 32]).is_err());
        assert_eq!(st.accounts[0].secrets, before);
        assert!(rekey(&mut st, None, &[3u8; 32]).is_err());
        // nothing to move: fine without an old key
        assert!(rekey(&mut empty_store(), None, &[3u8; 32]).is_ok());
    }

    #[test]
    fn imports_share_one_group_and_migrate() {
        let key = [9u8; 32];
        let mut st = empty_store();
        // Two legacy one-account-per-file imports plus a normal account.
        for (id, sid) in [("1", "s1"), ("2", "s2")] {
            let secrets = Secrets { cred_env: env(sid), ..Default::default() };
            st.accounts.push(Account { id: format!("cred-{id}"), name: id.into(), partition: String::new(), characters: vec![chr(id, id)], secrets: Some(seal(&key, &secrets)), imported: true, nickname: None, last_refreshed: None });
        }
        st.accounts.push(Account { id: "normal".into(), name: "n".into(), partition: "p".into(), characters: vec![], secrets: None, imported: false, nickname: None, last_refreshed: None });
        assert!(migrate_legacy_imported(&mut st, &key));
        assert_eq!(st.accounts.len(), 2);
        let g = st.accounts.iter().find(|a| a.id == "imported").unwrap();
        assert_eq!(g.characters.len(), 2);
        let s = unseal(&key, g.secrets.as_ref().unwrap()).unwrap();
        assert_eq!(s.imported["1"]["JX_SESSION_ID"], "s1");
        assert_eq!(s.imported["2"]["JX_SESSION_ID"], "s2");
        assert!(!migrate_legacy_imported(&mut st, &key)); // idempotent

        // Re-import swaps the session but keeps the character's settings.
        st.accounts.iter_mut().find(|a| a.id == "imported").unwrap().characters[0].hidden = true;
        st.accounts.iter_mut().find(|a| a.id == "imported").unwrap().characters[0].nickname = Some("Nick".into());
        add_imported(&mut st, &key, vec![(chr("1", "One"), env("fresh"))]);
        let g = st.accounts.iter().find(|a| a.id == "imported").unwrap();
        assert_eq!(g.characters.len(), 2);
        assert!(g.characters[0].hidden);
        assert_eq!(g.characters[0].nickname.as_deref(), Some("Nick")); // re-import keeps the nickname
        assert_eq!(g.characters[0].display_name.as_deref(), Some("One"));
        assert_eq!(unseal(&key, g.secrets.as_ref().unwrap()).unwrap().imported["1"]["JX_SESSION_ID"], "fresh");
    }

    #[test]
    fn parses_credentials_files() {
        let c = parse_credentials("#Do not share\n#date\nJX_ACCESS_TOKEN=\nJX_CHARACTER_ID=42\nJX_DISPLAY_NAME=Some Name\nJX_REFRESH_TOKEN=\nJX_SESSION_ID=abc\n").unwrap();
        assert_eq!(c.character_id, "42");
        assert_eq!(c.display_name.as_deref(), Some("Some Name"));
        assert_eq!(c.env.len(), 1); // blank tokens are dropped
        assert_eq!(c.env["JX_SESSION_ID"], "abc");
        let c = parse_credentials("JX_CHARACTER_ID=1\r\nJX_SESSION_ID=x\r\nJX_ACCESS_TOKEN=t\r\n").unwrap();
        assert_eq!(c.env["JX_ACCESS_TOKEN"], "t");
        assert!(parse_credentials("JX_CHARACTER_ID=1").is_err());
        assert!(parse_credentials("JX_SESSION_ID=x").is_err());
    }

    #[test]
    fn character_args_override_global() {
        let own = "--profile Alt".to_string();
        let global = "--debug".to_string();
        let blank = "  ".to_string();
        assert_eq!(pick_args(Some(&own), Some(&global)), "--profile Alt");
        assert_eq!(pick_args(None, Some(&global)), "--debug");
        assert_eq!(pick_args(Some(&blank), Some(&global)), "--debug");
        assert_eq!(pick_args(Some(&own), None), "--profile Alt");
        assert_eq!(pick_args(None, None), "");
    }

    #[test]
    fn splits_args() {
        assert_eq!(split_args(""), Vec::<String>::new());
        assert_eq!(split_args("  --debug   -J-Xmx2g "), vec!["--debug", "-J-Xmx2g"]);
        assert_eq!(split_args(r#"--profile "My Alt" --safe-mode"#), vec!["--profile", "My Alt", "--safe-mode"]);
        assert_eq!(split_args("--profile 'a b'"), vec!["--profile", "a b"]);
        assert_eq!(split_args(r#"--x """#), vec!["--x", ""]);
    }

    fn planning_store() -> Store {
        use crate::group::{GroupMember, LaunchGroup};
        let mut store = empty_store();
        store.settings.args.insert("runelite".into(), "GLOBAL".into());
        let mut a = Account { id: "a".into(), name: "A".into(), partition: "p".into(), characters: vec![chr("c1", "One"), chr("c2", "Two"), chr("c3", "Three")], secrets: None, imported: false, nickname: None, last_refreshed: None };
        a.characters[0].args.insert("runelite".into(), "OWN1".into());
        a.characters[1].favorite = true;
        a.characters[2].favorite = true;
        a.characters[2].nickname = Some("Nick".into());
        store.accounts.push(a);
        let mem = |c: &str, o: Option<&str>| GroupMember { account_id: "a".into(), character_id: c.into(), args: o.map(|v| HashMap::from([("runelite".to_string(), v.to_string())])).unwrap_or_default(), pos: None };
        let mut g = LaunchGroup::default();
        g.members = vec![mem("c3", Some("MEM3")), mem("zzz", None), mem("c1", None), mem("c2", None)];
        g.args.insert("runelite".into(), "GROUP".into());
        store.groups.push(g);
        store
    }

    #[test]
    fn group_options_chain_and_order() {
        let mut store = planning_store();
        let plan = plan_group(&store, &store.groups[0]);
        let got: Vec<_> = plan.iter().map(|p| (p.character_id.as_str(), p.args.as_str(), p.label.as_str())).collect();
        // custom order kept, unknown member skipped, member > group > character > global
        assert_eq!(got, vec![("c3", "MEM3", "Nick"), ("c1", "GROUP", "One"), ("c2", "GROUP", "Two")]);
        // without group options the character's own, then global, apply
        store.groups[0].args.clear();
        let got: Vec<_> = plan_group(&store, &store.groups[0]).iter().map(|p| p.args.clone()).collect();
        assert_eq!(got, vec!["MEM3", "OWN1", "GLOBAL"]);
    }

    #[test]
    fn favourites_use_play_button_options() {
        let plan = plan_favourites(&planning_store());
        let got: Vec<_> = plan.iter().map(|p| (p.character_id.as_str(), p.args.as_str())).collect();
        assert_eq!(got, vec![("c2", "GLOBAL"), ("c3", "GLOBAL")]);
    }

    #[test]
    fn single_group_from_0_4_0_is_carried_over_and_ids_assigned() {
        let dir = std::env::temp_dir().join(format!("multijag-test-{}", uuid::Uuid::new_v4()));
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::write(dir.join("accounts.json"), r#"{"accounts":[],"group":{"name":"Old","delaySecs":2,"members":[{"accountId":"a","characterId":"c"}]}}"#).unwrap();
        let store = Store::load(&dir);
        assert_eq!(store.groups.len(), 1);
        assert_eq!(store.groups[0].name, "Old");
        assert!(!store.groups[0].id.is_empty());
        store.save(&dir);
        let again = Store::load(&dir);
        assert_eq!(again.groups[0].id, store.groups[0].id);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn refresh_is_due_only_after_24_hours() {
        use super::refresh_due;
        let now = 1_000_000_000_000i64;
        let hour = 3_600_000i64;
        assert!(refresh_due(None, now));
        assert!(!refresh_due(Some(now - 23 * hour), now));
        assert!(refresh_due(Some(now - 24 * hour), now));
        assert!(refresh_due(Some(now - 30 * hour), now));
        assert!(refresh_due(Some(now + hour), now)); // clock moved backwards: don't trust it
    }

    #[test]
    fn every_known_client_has_a_default_path_entry() {
        let paths = crate::store::default_paths();
        for c in crate::store::CLIENTS {
            assert!(paths.contains_key(c), "missing default path entry for {c}");
        }
    }

    #[test]
    fn install_candidates_cover_other_drives_and_fall_back_to_first() {
        use crate::store::{jagex_game_path, windows_install_candidates};
        let c = windows_install_candidates("RuneScape\\RuneScape.exe");
        assert_eq!(c[0], "C:\\Program Files (x86)\\Jagex Launcher\\Games\\RuneScape\\RuneScape.exe");
        assert!(c.contains(&"D:\\Program Files (x86)\\Jagex Launcher\\Games\\RuneScape\\RuneScape.exe".to_string()));
        assert_eq!(jagex_game_path(&c), c[0]); // nothing of the sort exists on this machine
        assert_eq!(jagex_game_path(&[]), "");
    }
}
