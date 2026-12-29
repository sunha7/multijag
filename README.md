# MultiJag

An OSRS-only launcher that keeps several Jagex accounts signed in at the same time. Built with
[Tauri](https://tauri.app): a ~5 MB app that uses the OS webview, for Windows, macOS and Linux.

## Run / build

Needs Node 20+ and [Rust](https://rustup.rs). On Linux also `libwebkit2gtk-4.1-dev libdbus-1-dev`.

```
npm install
npm run dev      # run
npm run build    # installers in src-tauri/target/release/bundle
```

Pushing a `v*` tag (or running the workflow by hand) builds all three platforms in GitHub Actions.

On Windows, `build-windows.bat` does the install and build in one step.

### Distributing your own builds

Rust embeds source paths in the binary, including your Windows username (e.g. `C:\Users\<you>\.cargo\registry\...`). If you plan to distribute binaries built on your machine and don't want your username in them, rebuild the Rust code with `--remap-path-prefix`. `build-windows.bat` already does this for you; to do it by hand, set it in `src-tauri/.cargo/config.toml`:

```toml
[target.'cfg(all(windows, target_env = "msvc"))']
rustflags = [
  '--remap-path-prefix=C:\Users\<you>=~',
  '--remap-path-prefix=F:\path\to\project=.',
  '-Clink-arg=/PDBALTPATH:multijag.pdb',
]
```

Then check the result, e.g. `findstr /m /i <you> src-tauri\target\release\multijag.exe` should print nothing. Binaries built by the GitHub Actions workflow don't contain your username.

## Use

- **Add Jagex account** opens a Jagex sign-in window. Every account gets its own isolated webview
  data, so adding a second account doesn't sign the first out.
- Each account lists its characters. **Play** starts RuneLite or the official client (dropdown at
  the top) with that character's `JX_SESSION_ID` / `JX_CHARACTER_ID` / `JX_DISPLAY_NAME`. Run as many
  clients at once as you like.
- **RuneScape 3 (experimental)**: pick it in the client dropdown. It starts `rs2client` with your Jagex login the same way as the other clients, and has its own path and launch options under *Client paths* (found automatically when the Jagex Launcher installed it, including on other drives; it is the `RuneScape.exe` under the launcher's `Games\RuneScape` folder, not `rs2client.exe`. Change it if yours differs). It works with groups, favourites and per-character options like the others. Confirmed working with `RuneScape.exe` from the Jagex Launcher's install; imported credentials files are RuneLite-oriented.
- **Launch groups**: create as many groups as you like (**+ New group**; the cards sit at the top, and can be reordered with the arrows). Each group starts several characters with one click, in your chosen order with a pause between each (default 3 s). Each member can have its own options for the group, there are group-wide options, and each can have a window position/size (X, Y, width, height; use *Capture* on a running client to read its current spot). When launched through a group, the first non-blank options are used: the member's options in that group, then the group's, then the character's own (the ⚙ ones), then the global ones. Blank fields fall through to the next level, and the options are not merged (only the first non-blank set applies). The Play button keeps using the character's own, then global options. A member that fails to start is reported, and the rest carry on. *Launch all* in Favourites starts every favourite the same way (no positions). Window positioning is Windows-only and best-effort.
- **Auto-refresh:** an account's characters (and so its membership status) are re-read in the background if they haven't been refreshed in the last 24 hours; if they have, nothing happens. Pressing ↻ counts as a refresh. It only uses an account's existing game session and never opens a sign-in window: if the session has lapsed, the account is skipped until you press ↻ on it or launch from it. Imported credentials carry no membership information, so those characters show no membership status. Hover a character's membership text to see exactly what Jagex reported.
- The ✎ button next to an account or character sets a **nickname** (up to 40 characters). It is shown
  instead of the real name, which stays visible beside it in grey. Clear it to go back.
- Client paths are auto-detected where possible; change them under *Client paths*. On Linux, point
  RuneLite at an AppImage or `runelite` binary (Flatpak can't receive the session variables). The
  official client only exists on Windows.

## Where things live

Settings and encrypted tokens are in the app data folder (`%APPDATA%\local.multijag`,
`~/Library/Application Support/local.multijag`, `~/.local/share/local.multijag`). Tokens are
AES-256-GCM encrypted. The key is either held in the OS keychain or derived from a master password
(see Security below).

## Security

- **Keychain (default).** The key lives in Windows Credential Manager / macOS Keychain / Linux
  Secret Service. This stops casual access (copying the data folder, other users on the PC), but any
  program running as *you* can read that key, so it is not a defence against malware on your account.
- **Master password (optional, *Security* section).** The key is derived with Argon2id (64 MiB, 3
  passes) and never stored: the app asks for the password at startup and when it auto-locks (idle
  timer, default 15 minutes; *Lock* button in the header). While locked, no account data is shown or
  usable. Forgetting the password can't be recovered: you'd sign in to your accounts again.
- **Fails closed.** If the keychain can't be used, or the key is missing while accounts are saved,
  the app says so and leaves your data alone: it never invents a replacement key or writes one to a
  plain file. (Older versions did; a leftover `master.key` file is migrated into the keychain and
  removed.) Retry, set a master password, or as a last resort erase the saved accounts and start over.
- **Importing credentials** offers to overwrite and delete the original plaintext
  `credentials.properties` files afterwards. On SSDs and with backups, copies may survive.
- Launching hands the session to the client as environment variables, so other programs running as
  you can read it while the game is open. That is how the official launcher works too.

## How it works

`src-tauri/src/jagex.rs` follows the official launcher's flow, taken from its logs and cache:

1. OAuth2 + PKCE login as `com_jagex_auth_desktop_launcher`. The redirect to `jagex:code=…` is
   cancelled inside the app, so the real launcher never sees it.
2. A consent request for the game client (`1fddee4e-…`, redirect `http://localhost`) returns a game
   `id_token`.
3. `POST auth.runescape.com/game-session/v1/sessions` returns a session ID, then
   `GET …/v1/accounts` returns the characters.

Before each launch the session is checked and rebuilt from the refresh token if it has expired.

## Trademarks

The Jagex logo in the footer is Jagex's trademark, used only as a link to Jagex Account Management. MultiJag is an unofficial community tool and isn't affiliated with or endorsed by Jagex. RuneLite is a third-party client; see the [Jagex EULA](https://legal.jagex.com/docs/terms/eula#id-5.-other-third-party-services-integration-and-third-party-software-acknowledgments).
