// Learn more about Tauri commands at https://tauri.app/develop/calling-rust/
use once_cell::sync::OnceCell;
use std::env;
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::Mutex;
use tauri::{path::BaseDirectory, AppHandle, Emitter, Listener, Manager};

mod feedback;
mod platform;
mod processes;
mod rpc;
mod runner;
mod steam;
mod system;

// Global static instance of the Discord client
static DISCORD_CLIENT: OnceCell<Mutex<Option<rpc::Client>>> = OnceCell::new();

fn get_discord_client() -> &'static Mutex<Option<rpc::Client>> {
    DISCORD_CLIENT.get_or_init(|| Mutex::new(None))
}

fn runner_resource_name() -> &'static str {
    "data/quest-runner.exe"
}

/// The program to copy as the fake game. Off Windows there is no separate runner: the app itself
/// is copied and, started with `--title`, just idles (see `run_as_dummy`).
fn runner_template(handle: &AppHandle) -> Result<PathBuf, String> {
    if cfg!(windows) {
        resolve_runner_template(handle)
    } else {
        env::current_exe().map_err(|e| format!("Failed to locate the app: {e}"))
    }
}

// Discord application IDs are 64-bit snowflakes. They are passed as strings because a JS number
// can't represent them exactly, and are validated since they become a folder name.
fn game_folder_path(exe_dir: &Path, path: &str, app_id: &str) -> Result<PathBuf, String> {
    if app_id.is_empty() || !app_id.chars().all(|c| c.is_ascii_digit()) {
        return Err(format!("Invalid app id: {}", app_id));
    }

    // `path` is a relative folder inside the game's folder: nothing absolute, no `..`.
    let mut folder = exe_dir.join("games").join(app_id);
    for part in path.split(['/', '\\']).filter(|p| !p.is_empty()) {
        platform::validate_file_name(part).map_err(|_| format!("Invalid game path: {path:?}"))?;
        folder.push(part);
    }
    Ok(folder)
}

/// Where the `games` folder lives: next to the exe on Windows (as before); elsewhere in the app's
/// data folder, because the exe sits inside the .app bundle / install prefix.
fn games_root(handle: &AppHandle) -> PathBuf {
    let beside_exe = || env::current_exe().unwrap_or_default().parent().map(Path::to_path_buf).unwrap_or_default();
    if cfg!(windows) {
        beside_exe()
    } else {
        handle.path().app_local_data_dir().unwrap_or_else(|_| beside_exe())
    }
}

/// Where the fake exe goes under the game folder. On macOS Discord lists apps as `roblox.app` and
/// recognises them by a running binary inside the bundle, so those become `roblox.app/Contents/MacOS/roblox`.
fn executable_rel_path(executable_name: &str) -> Result<PathBuf, String> {
    platform::validate_file_name(executable_name)?;
    Ok(match executable_name.strip_suffix(".app") {
        Some(stem) if !stem.is_empty() => Path::new(executable_name).join("Contents/MacOS").join(stem),
        _ => PathBuf::from(executable_name),
    })
}

/// Give a fake `X.app` the Info.plist that makes macOS treat it as an application bundle.
fn write_info_plist(executable_name: &str, game_folder: &Path) {
    let Some(stem) = executable_name.strip_suffix(".app").filter(|s| !s.is_empty()) else { return };
    let stem = stem.replace('&', "&amp;");
    let plist = format!(
        "<?xml version=\"1.0\" encoding=\"UTF-8\"?>\n<plist version=\"1.0\"><dict>\n<key>CFBundleExecutable</key><string>{stem}</string>\n<key>CFBundleIdentifier</key><string>dqc.fake.{id}</string>\n<key>CFBundleName</key><string>{stem}</string>\n<key>CFBundlePackageType</key><string>APPL</string>\n</dict></plist>\n",
        id = stem.chars().filter(|c| c.is_ascii_alphanumeric()).collect::<String>()
    );
    let _ = fs::write(game_folder.join(executable_name).join("Contents/Info.plist"), plist);
}

fn resolve_runner_template(handle: &AppHandle) -> Result<PathBuf, String> {
    handle
        .path()
        .resolve(runner_resource_name(), BaseDirectory::Resource)
        .map_err(|e| format!("Failed to resolve runner template: {}", e))
}

#[tauri::command(rename_all = "snake_case")]
async fn create_fake_game(
    handle: tauri::AppHandle,
    path: &str,
    executable_name: &str,
    app_id: String,
) -> Result<String, String> {
    let game_folder_path = game_folder_path(&games_root(&handle), path, &app_id)?;

    let target_executable_path = game_folder_path.join(executable_rel_path(executable_name)?);

    match fs::create_dir_all(target_executable_path.parent().unwrap_or(&game_folder_path)) {
        Ok(_) => {}
        Err(e) => return Err(format!("Failed to create game folder: {}", e)),
    };

    let resource_path = runner_template(&handle)?;

    match fs::copy(&resource_path, &target_executable_path) {
        Ok(_) => {
            write_info_plist(executable_name, &game_folder_path);
            Ok(format!(
            "Dummy executable copied to: {:?}",
            target_executable_path
        ))
        }
        Err(e) => Err(format!("Failed to copy dummy executable: {}", e)),
    }
}

#[tauri::command(rename_all = "snake_case")]
async fn run_background_process(
    handle: tauri::AppHandle,
    name: &str,
    path: &str,
    executable_name: &str,
    app_id: String,
) -> Result<String, String> {
    let game_folder_path = game_folder_path(&games_root(&handle), path, &app_id)?;
    let executable_path = game_folder_path.join(executable_rel_path(executable_name)?);

    // Pressing Play twice must not start a second copy (Stop would only end one of them).
    if processes::is_running(executable_name) {
        return Ok("Already running".to_string());
    }

    let mut cmd = std::process::Command::new(&executable_path);
    cmd.args(["--title", name]).current_dir(game_folder_path);

    match cmd.spawn() {
        Ok(child) => {
            processes::register_child(executable_name, child);
            Ok("Process started successfully".to_string())
        }
        Err(e) => Err(format!("Failed to start process: {}", e)),
    }
}

#[tauri::command(rename_all = "snake_case")]
async fn stop_process(exec_name: String) -> Result<(), String> {
    platform::kill_by_name(&exec_name)
}

/// Lock the global client slot, recovering if a previous holder panicked.
fn lock_discord_client() -> std::sync::MutexGuard<'static, Option<rpc::Client>> {
    get_discord_client()
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner())
}

/// Usage: Calling from JS:
/// ```javascript
/// await invoke('connect_to_discord_rpc_3', { activity_json });
/// emit('event_disconnect');
/// ```
/// Emits `client_connecting`, then `client_connected` or `client_error` (e.g. Discord not running).
#[tauri::command(rename_all = "snake_case")]
fn connect_to_discord_rpc_3(handle: AppHandle, activity_json: String) -> Result<(), String> {
    let app = handle.clone();

    let event_connecting = "client_connecting";
    let event_connected = "client_connected";
    let event_error = "client_error";
    let event_disconnect = "event_disconnect";

    let activity = runner::parse_activity_json(&activity_json)?;

    let connecting_payload = serde_json::json!({
        "app_id": activity.app_id,
    });

    // Drop any previous client so only one activity is active at a time.
    drop(lock_discord_client().take());

    let task = tauri::async_runtime::spawn(async move {
        handle
            .emit(event_connecting, connecting_payload)
            .unwrap_or_else(|e| eprintln!("Failed to emit event: {}", e));

        let client = match runner::set_activity(activity_json).await {
            Ok(client) => client,
            Err(e) => {
                eprintln!("Failed to set activity: {}", e);
                handle
                    .emit(event_error, serde_json::json!({ "message": e }))
                    .unwrap_or_else(|e| eprintln!("Failed to emit event: {}", e));
                return;
            }
        };

        let connected_payload = serde_json::json!({
            "app_id": activity.app_id,
        });

        *lock_discord_client() = Some(client);

        handle
            .emit(event_connected, connected_payload)
            .unwrap_or_else(|e| {
                eprintln!("Failed to emit event: {}", e);
            });

        handle.listen(event_disconnect, move |_| {
            println!("Disconnecting from Discord RPC inner");
            tauri::async_runtime::spawn(async move {
                let client_option = lock_discord_client().take();
                if let Some(client) = client_option {
                    client.discord.disconnect().await;
                    println!("Disconnected from Discord RPC inner");
                }
            });
        });
    });

    app.listen(event_disconnect, move |_| {
        println!("Disconnecting from Discord RPC...");
        task.abort();
    });

    Ok(())
}

// Return errors instead of unwrapping so the frontend can fall back to the next game list source.
async fn fetch_text(url: &str) -> Result<tauri::ipc::Response, String> {
    let result = async {
        let res = tauri_plugin_http::reqwest::get(url)
            .await
            .map_err(|e| format!("Request to {} failed: {}", url, e))?;
        let res = res
            .error_for_status()
            .map_err(|e| format!("Request to {} failed: {}", url, e))?;
        res.text()
            .await
            .map_err(|e| format!("Failed to read response from {}: {}", url, e))
    }
    .await;

    match &result {
        Ok(body) => println!("Fetched game list from {} ({} bytes)", url, body.len()),
        Err(e) => eprintln!("Game list fetch failed: {}", e),
    }
    result.map(tauri::ipc::Response::new)
}

#[tauri::command(rename_all = "snake_case")]
async fn fetch_gamelist_gh_mirror() -> Result<tauri::ipc::Response, String> {
    fetch_text("https://cmxau.github.io/discord-quest-completer/detectable.json").await
}

#[tauri::command(rename_all = "snake_case")]
async fn fetch_gamelist_from_discord() -> Result<tauri::ipc::Response, String> {
    fetch_text("https://discord.com/api/applications/detectable").await
}

fn steam_registry_path(handle: &AppHandle) -> Result<PathBuf, String> {
    let dir = handle
        .path()
        .app_data_dir()
        .map_err(|e| format!("Failed to resolve app data folder: {}", e))?;
    Ok(dir.join("steam_fakes.json"))
}
/// Fetch Steam's app info (from the community steamcmd.net mirror) for an app id.
async fn fetch_steam_app_json(steam_id: &str) -> Result<serde_json::Value, String> {
    let url = format!("https://api.steamcmd.net/v1/info/{}", steam_id);
    let client = tauri_plugin_http::reqwest::Client::builder()
        .timeout(std::time::Duration::from_secs(15))
        .build()
        .map_err(|e| e.to_string())?;
    let res = client.get(&url).send().await.map_err(|e| e.to_string())?;
    let text = res
        .error_for_status()
        .map_err(|e| e.to_string())?
        .text()
        .await
        .map_err(|e| e.to_string())?;
    serde_json::from_str(&text).map_err(|e| e.to_string())
}

/// Install folder and launch exe for a Steam app, plus whether Steam is installed here. Network
/// problems are not an error: the fields are just empty and `lookup_failed` is set.
#[tauri::command(rename_all = "snake_case")]
async fn steam_game_info(steam_id: String) -> Result<steam::SteamGameInfo, String> {
    if steam_id.is_empty() || !steam_id.chars().all(|c| c.is_ascii_digit()) {
        return Err(format!("Invalid Steam app id: {}", steam_id));
    }
    let mut info = steam::SteamGameInfo {
        steam_found: steam::find_steamapps_dir().is_some(),
        ..Default::default()
    };

    // This is a free community service that can rate-limit or hiccup, so try twice before giving up.
    for attempt in 1..=2 {
        match fetch_steam_app_json(&steam_id).await.map(|json| steam::parse_steamcmd_info(&json, &steam_id)) {
            // Every real app has an install folder; none means the response had no data for it.
            Ok((Some(installdir), exe)) => {
                info.installdir = Some(installdir);
                info.exe = exe;
                return Ok(info);
            }
            Ok((None, _)) => eprintln!("Steam info for {} had no install folder (attempt {})", steam_id, attempt),
            Err(e) => eprintln!("Steam info lookup failed for {} (attempt {}): {}", steam_id, attempt, e),
        }
        if attempt == 1 {
            let _ = tauri::async_runtime::spawn_blocking(|| std::thread::sleep(std::time::Duration::from_millis(700))).await;
        }
    }

    info.lookup_failed = true;
    Ok(info)
}

/// Create a fake Steam install for `steam_id` (manifest + dummy exe) and start the exe.
/// Returns the exe file name (what `stop_steam_game` needs) and where the exe was created.
#[tauri::command(rename_all = "snake_case")]
async fn launch_steam_game(
    handle: AppHandle,
    steam_id: String,
    name: String,
    install_dir: String,
    exe_name: String,
) -> Result<steam::LaunchedSteamGame, String> {
    let steamapps = steam::find_steamapps_dir().ok_or_else(|| "Steam installation not found".to_string())?;
    let registry = steam_registry_path(&handle)?;
    let runner = runner_template(&handle)?;

    // Fill the manifest from Steam's own build and depot data so it looks like a finished install.
    // If that data can't be fetched, fall back to a minimal manifest instead of failing the launch.
    let build = match fetch_steam_app_json(&steam_id).await {
        Ok(json) => steam::parse_steam_build(&json, &steam_id),
        Err(e) => {
            eprintln!("Steam build lookup failed for {}: {}", steam_id, e);
            None
        }
    };

    let prepared = steam::prepare_fake_with_build(
        &steamapps, &registry, &runner, &steam_id, &name, &install_dir, &exe_name, build.as_ref(),
    )?;

    // Both files must really be there: Discord needs the manifest as well as the exe. Fail loudly
    // (and undo) instead of starting a game that can never be detected.
    if !prepared.acf_path.is_file() || !prepared.exe_path.is_file() {
        let _ = steam::cleanup_fake(&steamapps, &registry, &steam_id);
        return Err(format!(
            "The Steam manifest or the exe was not created (manifest: {:?}, exe: {:?})",
            prepared.acf_path, prepared.exe_path
        ));
    }

    let file_name = prepared
        .exe_path
        .file_name()
        .map(|n| n.to_string_lossy().to_string())
        .unwrap_or(exe_name);

    if processes::is_running(&file_name) {
        return Ok(steam::LaunchedSteamGame {
            file_name,
            exe_path: prepared.exe_path.to_string_lossy().to_string(),
            manifest_from_steam: build.is_some(),
            manifest_path: prepared.acf_path.to_string_lossy().to_string(),
        });
    }

    match std::process::Command::new(&prepared.exe_path)
        .args(["--title", &name])
        .current_dir(&prepared.game_dir)
        .spawn()
    {
        Ok(child) => processes::register_child(&file_name, child),
        Err(e) => {
            let _ = steam::cleanup_fake(&steamapps, &registry, &steam_id);
            return Err(format!("Failed to start process: {}", e));
        }
    }

    Ok(steam::LaunchedSteamGame {
        file_name,
        exe_path: prepared.exe_path.to_string_lossy().to_string(),
        manifest_from_steam: build.is_some(),
        manifest_path: prepared.acf_path.to_string_lossy().to_string(),
    })
}

/// Open the game's folder in Explorer: the running dummy exe highlighted, else the install folder,
/// else the Steam library folder it would be created in. Never opens anything outside the library.
#[tauri::command(rename_all = "snake_case")]
async fn open_steam_folder(install_dir: String, exe_path: Option<String>) -> Result<(), String> {
    let steamapps = steam::find_steamapps_dir().ok_or_else(|| "Steam installation not found".to_string())?;
    match steam::resolve_open_target(&steamapps, &install_dir, exe_path.as_deref())? {
        steam::OpenTarget::Select(file) => platform::reveal(&file, true),
        steam::OpenTarget::Folder(dir) => platform::reveal(&dir, false),
    }
}

/// Kill the fake game's process, then remove the manifest, folder and exe we created for it. The
/// process needs a moment to release the exe before it can be deleted, so this retries briefly.
fn stop_and_cleanup(steamapps: &Path, registry: &Path, steam_id: &str, exe_filename: &str) -> Result<(), String> {
    let _ = platform::kill_by_name(exe_filename);

    let mut last_error = String::new();
    for _ in 0..10 {
        match steam::cleanup_fake(steamapps, registry, steam_id) {
            Ok(_) => return Ok(()),
            Err(e) => {
                last_error = e;
                std::thread::sleep(std::time::Duration::from_millis(300));
            }
        }
    }
    Err(last_error)
}

/// Stop the fake game's process and, unless the user keeps Steam entries, remove the manifest, folder
/// and exe we created for it. Returns whether the entry was removed.
#[tauri::command(rename_all = "snake_case")]
async fn stop_steam_game(handle: AppHandle, steam_id: String, exe_filename: String) -> Result<bool, String> {
    if system::KEEP_STEAM_ENTRIES.load(std::sync::atomic::Ordering::Relaxed) {
        let _ = platform::kill_by_name(&exe_filename);
        return Ok(false);
    }

    let steamapps = steam::find_steamapps_dir().ok_or_else(|| "Steam installation not found".to_string())?;
    let registry = steam_registry_path(&handle)?;

    tauri::async_runtime::spawn_blocking(move || stop_and_cleanup(&steamapps, &registry, &steam_id, &exe_filename).map(|_| true))
        .await
        .map_err(|e| e.to_string())?
}

/// Every fake Steam install the app has recorded (for the Settings panel).
#[tauri::command(rename_all = "snake_case")]
async fn list_steam_fakes(handle: AppHandle) -> Result<Vec<steam::FakeSummary>, String> {
    steam::list_fakes(&steam_registry_path(&handle)?)
}

/// Stop and remove one recorded fake install, or all of them when `steam_id` is empty. Returns how
/// many were removed; the error lists the ones that could not be (e.g. the exe is still in use).
#[tauri::command(rename_all = "snake_case")]
async fn remove_steam_fakes(handle: AppHandle, steam_id: Option<String>) -> Result<usize, String> {
    let steamapps = steam::find_steamapps_dir().ok_or_else(|| "Steam installation not found".to_string())?;
    let registry = steam_registry_path(&handle)?;

    tauri::async_runtime::spawn_blocking(move || {
        let fakes: Vec<_> = steam::list_fakes(&registry)?
            .into_iter()
            .filter(|fake| steam_id.as_deref().map_or(true, |id| fake.steam_id == id))
            .collect();
        let (mut removed, mut errors) = (0, Vec::new());
        for fake in fakes {
            match stop_and_cleanup(&steamapps, &registry, &fake.steam_id, &fake.exe_name) {
                Ok(()) => removed += 1,
                Err(e) => errors.push(format!("{} ({}): {}", fake.folder_name, fake.steam_id, e)),
            }
        }
        if errors.is_empty() { Ok(removed) } else { Err(errors.join("; ")) }
    })
    .await
    .map_err(|e| e.to_string())?
}

/// Quitting: stop the dummy games and remove the Steam entries they made, if the user wants that.
fn on_exit(app: &AppHandle) {
    if !system::STOP_ON_EXIT.load(std::sync::atomic::Ordering::Relaxed) {
        return;
    }
    let killed = processes::kill_all();
    if system::KEEP_STEAM_ENTRIES.load(std::sync::atomic::Ordering::Relaxed) {
        return; // the user wants the Steam entries to stay
    }
    let (Some(steamapps), Ok(registry)) = (steam::find_steamapps_dir(), steam_registry_path(app)) else {
        return;
    };
    if killed > 0 {
        std::thread::sleep(std::time::Duration::from_millis(400)); // let Windows release the exes
    }
    for _ in 0..3 {
        let (_, kept) = steam::cleanup_all(&steamapps, &registry);
        if kept == 0 {
            break;
        }
        std::thread::sleep(std::time::Duration::from_millis(400));
    }
}

/// The fake game's window off Windows is the frontend's `public/dummy.html`, with the title passed
/// percent-encoded in the query (the page sets it as plain text).
#[cfg(not(windows))]
fn dummy_window_url(title: &str) -> tauri::WebviewUrl {
    let encoded: String = title.bytes().map(|b| if b.is_ascii_alphanumeric() { (b as char).to_string() } else { format!("%{b:02X}") }).collect();
    tauri::WebviewUrl::App(format!("dummy.html?t={encoded}").into())
}

#[cfg_attr(mobile, tauri::mobile_entry_point)]
pub fn run() {
    #[allow(unused_mut)]
    let mut context = tauri::generate_context!();

    // Off Windows the fake game is a copy of this binary started as `<exe> --title <name>`. It shows
    // the same card as the Windows runner (name, status, Stop): Discord on macOS ignores processes
    // without a window.
    #[cfg(not(windows))]
    if env::args().nth(1).as_deref() == Some("--title") {
        let title = env::args().nth(2).unwrap_or_default();
        context.config_mut().app.windows.clear();
        tauri::Builder::default()
            .setup(move |app| {
                let handle = app.handle().clone();
                tauri::WebviewWindowBuilder::new(app, "dummy", dummy_window_url(&title))
                    .title(&title)
                    .inner_size(640.0, 400.0)
                    // The Stop button navigates to dqc://stop; quit instead of navigating.
                    .on_navigation(move |url| {
                        if url.scheme() == "dqc" {
                            handle.exit(0);
                            return false;
                        }
                        true
                    })
                    .build()?;
                Ok(())
            })
            .run(context)
            .expect("error while running the dummy game");
        return;
    }

    let app = tauri::Builder::default()
        // Must be first: a second launch (for example "start with Windows" plus a manual start)
        // just brings the running window forward and exits.
        .plugin(tauri_plugin_single_instance::init(|app, _args, _cwd| {
            system::show_main_window(app);
        }))
        .plugin(tauri_plugin_dialog::init())
        .on_window_event(|window, event| {
            // With "close to tray" on, the close button only hides the window.
            if let tauri::WindowEvent::CloseRequested { api, .. } = event {
                if system::CLOSE_TO_TRAY.load(std::sync::atomic::Ordering::Relaxed)
                    && system::TRAY_OK.load(std::sync::atomic::Ordering::Relaxed)
                {
                    api.prevent_close();
                    let _ = window.hide();
                }
            }
        })
        .setup(|app| {
            system::load_behavior(app.handle());
            // No tray (e.g. Linux without appindicator) must not stop the app from starting.
            if let Err(e) = system::setup_tray(app) {
                eprintln!("Tray icon unavailable: {e}");
            }
            system::hide_window_if_started_minimized(app);
            // Remove fake Steam installs left behind if the app was closed while a game was running.
            // (Skipped when the user keeps Steam entries: those are meant to stay until removed.)
            let keep = system::KEEP_STEAM_ENTRIES.load(std::sync::atomic::Ordering::Relaxed);
            if let (false, Some(steamapps), Ok(registry)) = (keep, steam::find_steamapps_dir(), steam_registry_path(app.handle())) {
                let (cleaned, kept) = steam::cleanup_all(&steamapps, &registry);
                if cleaned + kept > 0 {
                    println!("Steam fake cleanup: {} removed, {} still in use", cleaned, kept);
                }
            }
            Ok(())
        })
        .invoke_handler(tauri::generate_handler![
            create_fake_game,
            stop_process,
            connect_to_discord_rpc_3,
            run_background_process,
            processes::running_exes,
            fetch_gamelist_gh_mirror,
            fetch_gamelist_from_discord,
            steam_game_info,
            launch_steam_game,
            stop_steam_game,
            open_steam_folder,
            list_steam_fakes,
            remove_steam_fakes,
            system::set_behavior,
            system::discord_status,
            system::check_for_update,
            system::open_release_page,
            system::open_link,
            system::export_log,
            system::get_autostart,
            system::set_autostart,
            feedback::open_issue_page,
            feedback::windows_version,
            feedback::current_user_name
        ])
        .build(context)
        .expect("error while building tauri application");

    app.run(|handle, event| {
        match event {
            tauri::RunEvent::Exit => on_exit(handle),
            // Clicking the Dock icon while the window is hidden (close-to-tray) brings it back.
            #[cfg(target_os = "macos")]
            tauri::RunEvent::Reopen { has_visible_windows: false, .. } => system::show_main_window(handle),
            _ => {}
        }
    });
}

#[cfg(test)]
mod path_tests {
    use super::*;

    #[test]
    fn game_paths_cannot_leave_the_games_folder() {
        let root = Path::new("root");
        assert_eq!(game_folder_path(root, "win64\\bin", "123").unwrap(), root.join("games/123/win64/bin"));
        assert_eq!(game_folder_path(root, "", "123").unwrap(), root.join("games/123"));
        for bad in ["..", "../x", "a/../../x", "a\\..\\x", "C:\\x", "a\0b"] {
            assert!(game_folder_path(root, bad, "123").is_err(), "{bad:?}");
        }
        assert!(game_folder_path(root, "", "1/../2").is_err());
        for bad in ["../x", "a/b", "", ".."] {
            assert!(executable_rel_path(bad).is_err(), "{bad:?}");
        }
        assert!(executable_rel_path("roblox.app").unwrap().ends_with("Contents/MacOS/roblox"));
    }
}
