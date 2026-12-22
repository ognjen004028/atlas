//! The window and the tray icon, around the server that `atlas serve` runs too.
//!
//! Closing the window frees it, and with it nearly all the memory the app takes; the server and the tray icon stay,
//! unless `on_close = "quit"`. The page is an ordinary web page: it has no access to Tauri, and what it wants from the
//! app it asks the server for, which asks here through `web::Host`.

use crate::shortcuts;
use anyhow::{Context, Result};
use atlas::app::{self, Memory};
use atlas::config::{self, OnClose};
use atlas::web::{self, AppState, End};
use atlas::{db, update};
use rfd::{MessageButtons, MessageDialog, MessageDialogResult, MessageLevel};
use std::path::PathBuf;
use std::process::{Command, Stdio};
use std::sync::{Arc, Mutex, mpsc};
use std::time::Duration;
use tauri::menu::{Menu, MenuBuilder, MenuItemBuilder};
use tauri::tray::{MouseButton, MouseButtonState, TrayIconBuilder, TrayIconEvent};
use tauri::webview::{Color, NewWindowResponse, PageLoadEvent};
use tauri::{AppHandle, Manager, RunEvent, Theme, WebviewUrl, WebviewWindowBuilder, WindowEvent};
use tauri_plugin_window_state::{AppHandleExt, StateFlags};

const WINDOW: &str = "main";
const TRAY: &str = "atlas";
/// Where and how large the window was; not whether it was visible, which is for each start to say.
const REMEMBERED: StateFlags = StateFlags::SIZE.union(StateFlags::POSITION).union(StateFlags::MAXIMIZED);

/// What the app keeps while it runs.
struct Atlas {
    state: Arc<AppState>,
    config: PathBuf,
    rt: tokio::runtime::Handle,
    /// Where the page is.
    url: Arc<Mutex<String>>,
    memory: Mutex<Memory>,
    /// Held while the window is being made, so that two quick clicks make one.
    opening: Mutex<()>,
}

impl Atlas {
    fn remember(&self, change: impl FnOnce(&mut Memory)) {
        let mut memory = self.memory.lock().unwrap();
        change(&mut memory);
        // At worst a note is shown again.
        let _ = memory.save(&app::memory_path());
    }
}

/// How the app was started.
#[derive(Default)]
struct Start {
    config: Option<String>,
    /// The part of the page to open, as after the # of its address.
    at: Option<String>,
    /// Only the tray icon.
    hidden: bool,
    /// Another atlas-app started this one and is about to end.
    after: bool,
}

impl Start {
    fn parse(args: impl IntoIterator<Item = String>) -> Start {
        let mut start = Start::default();
        let mut args = args.into_iter();
        while let Some(a) = args.next() {
            match a.as_str() {
                "--config" => start.config = args.next(),
                "--at" => start.at = args.next(),
                "--hidden" => start.hidden = true,
                "--after" => start.after = true,
                _ => {}
            }
        }
        start
    }
}

pub fn main() {
    if std::env::args().any(|a| a == "--version" || a == "-V") {
        // How an update checks what it downloaded. There is no console, but there is a pipe.
        println!("atlas {}", update::CURRENT);
        return;
    }
    // Nobody sees stderr.
    std::panic::set_hook(Box::new(|p| alert("Atlas ran into a problem", &p.to_string())));
    if let Err(e) = run(Start::parse(std::env::args().skip(1))) {
        fail(&e);
    }
}

fn alert(title: &str, text: &str) {
    MessageDialog::new().set_level(MessageLevel::Error).set_title(title).set_description(text).show();
}

fn fail(e: &anyhow::Error) -> ! {
    alert("Atlas could not start", &format!("{e:#}"));
    std::process::exit(1)
}

fn run(start: Start) -> Result<()> {
    if start.after {
        // The old process holds the other end of this pipe for as long as it lives, and with it the port, the binary
        // and the claim to be the only one.
        let _ = std::io::copy(&mut std::io::stdin(), &mut std::io::sink());
    }
    update::clean_up(update::remember_exe()?);
    // An absolute name keeps it with the rest of what Atlas stores, instead of in a folder in AppData.
    let remembered = config::home_dir().join(".atlas").join("window.json").to_string_lossy().into_owned();
    let window_state = tauri_plugin_window_state::Builder::new().with_state_flags(REMEMBERED).with_filename(remembered);
    tauri::Builder::default()
        .plugin(tauri_plugin_single_instance::init(|app, args, _| started_again(app, &args)))
        .plugin(window_state.build())
        .setup(move |app| {
            if let Err(e) = set_up(app.handle(), start) {
                fail(&e);
            }
            Ok(())
        })
        .on_window_event(|window, event| match event {
            WindowEvent::CloseRequested { api, .. } => {
                if !may_close(window.app_handle()) {
                    api.prevent_close();
                }
            }
            WindowEvent::Destroyed => {
                let _ = window.app_handle().save_window_state(REMEMBERED);
            }
            _ => {}
        })
        .build(tauri::generate_context!("app/tauri.conf.json"))
        .context("starting the window system")?
        .run(|app, event| {
            // Without a code it is the last window closing, not somebody quitting.
            if let RunEvent::ExitRequested { code: None, api, .. } = event
                && app.state::<Atlas>().state.cfg().on_close == OnClose::Tray
            {
                api.prevent_exit();
            }
        });
    Ok(())
}

fn set_up(app: &AppHandle, start: Start) -> Result<()> {
    let mut memory = Memory::load(&app::memory_path());
    if let Some(named) = &start.config {
        memory.config = Some(app::named_config(named)?);
        memory.save(&app::memory_path())?;
    }
    let config = app::config_path(&memory);
    // Without a config, or with a broken one, the page says so and helps.
    let (cfg, _) = config::load_or_setup(&config);
    let conn = db::open(&cfg.db)?;
    let url = Arc::new(Mutex::new(String::new()));
    let (ready, is_ready) = mpsc::channel();
    let host = Host { app: app.clone(), url: url.clone(), ready: ready.clone() };
    let state = Arc::new(AppState::new(cfg, Some(config.clone()), conn).hosted(Arc::new(host)));
    let rt = web::runtime()?;
    let first_start = !memory.shortcuts;
    app.manage(Atlas {
        state: state.clone(),
        config,
        rt: rt.handle().clone(),
        url,
        memory: Mutex::new(memory),
        opening: Mutex::new(()),
    });

    let handle = app.clone();
    std::thread::spawn(move || {
        let end = rt.block_on(web::serve(state));
        rt.shutdown_background();
        let end = end.and_then(|end| match end {
            End::Restart => restart(&handle, true),
            End::Quit => {
                handle.exit(0);
                Ok(())
            }
        });
        // While the app is starting, `set_up` says what went wrong. Later there is nobody else to.
        if let Err(e) = end
            && let Err(mpsc::SendError(Err(e))) = ready.send(Err(e))
        {
            fail(&e);
        }
    });
    is_ready.recv().context("the server ended")??;

    make_tray(app)?;
    if !start.hidden {
        open_window(app, start.at);
    }
    if first_start && !update::is_cargo_build(update::remember_exe()?) {
        make_shortcuts(app);
    }
    update_while_closed(app.clone());
    Ok(())
}

/// What the server tells and asks the app.
struct Host {
    app: AppHandle,
    url: Arc<Mutex<String>>,
    ready: mpsc::Sender<Result<()>>,
}

impl web::Host for Host {
    fn listening(&self, url: &str) {
        *self.url.lock().unwrap() = url.to_string();
        let _ = self.ready.send(Ok(()));
    }

    fn updated(&self) {
        if let (Some(tray), Ok(menu)) = (self.app.tray_by_id(TRAY), tray_menu(&self.app)) {
            let _ = tray.set_menu(Some(menu));
        }
    }

    fn is_app(&self) -> bool {
        true
    }

    fn pick_folder(&self) -> Option<PathBuf> {
        let mut dialog = rfd::FileDialog::new().set_title("Choose a repository");
        if let Some(window) = self.app.get_webview_window(WINDOW) {
            dialog = dialog.set_parent(&window);
        }
        dialog.pick_folder()
    }
}

/// Somebody started Atlas while it runs: show it. With another config than the one in use, move to that.
fn started_again(app: &AppHandle, args: &[String]) {
    let atlas = app.state::<Atlas>();
    let named = Start::parse(args.iter().cloned()).config.and_then(|c| app::named_config(&c).ok());
    if let Some(config) = named.filter(|c| *c != atlas.config) {
        atlas.remember(|m| m.config = Some(config));
        return unless_unsaved(app, "Open the other config", |app| report(restart(app, true)));
    }
    open_window(app, None);
}

fn report(r: Result<()>) {
    if let Err(e) = r {
        alert("Atlas ran into a problem", &format!("{e:#}"));
    }
}

/// Shows the window, making it if it was closed. Returns at once: WebView2 needs the event loop free while it starts.
fn open_window(app: &AppHandle, at: Option<String>) {
    let app = app.clone();
    std::thread::spawn(move || report(show_window(&app, at)));
}

fn show_window(app: &AppHandle, at: Option<String>) -> Result<()> {
    let atlas = app.state::<Atlas>();
    let _one = atlas.opening.lock().unwrap();
    if let Some(window) = app.get_webview_window(WINDOW) {
        window.unminimize()?;
        window.show()?;
        window.set_focus()?;
        return Ok(());
    }
    let mut url: tauri::Url = atlas.url.lock().unwrap().parse()?;
    url.set_fragment(at.as_deref());
    let (here, state) = (atlas.url.clone(), atlas.state.clone());
    WebviewWindowBuilder::new(app, WINDOW, WebviewUrl::External(url))
        .title("Atlas")
        // Otherwise WebView2 makes a folder next to the program.
        .data_directory(config::home_dir().join(".atlas").join("window"))
        .inner_size(1240.0, 860.0)
        .min_inner_size(420.0, 420.0)
        .theme(Some(Theme::Dark))
        // The page's own background, for the moment before it is drawn.
        .background_color(Color(28, 26, 24, 255))
        .zoom_hotkeys_enabled(true)
        // Files are dropped on the page, as in a browser.
        .disable_drag_drop_handler()
        .on_navigation(move |to| {
            let ours = to.scheme() == "about" || to.origin().ascii_serialization() == *here.lock().unwrap();
            if !ours {
                open_link(to.as_str());
            }
            ours
        })
        .on_new_window(|to, _| {
            open_link(to.as_str());
            NewWindowResponse::Deny
        })
        .on_page_load(move |_, load| {
            // A page that loads again has no draft.
            if matches!(load.event(), PageLoadEvent::Started) {
                state.set_unsaved(false);
            }
        })
        .build()
        .context("opening the window, which needs Microsoft Edge WebView2")?
        .set_focus()?;
    Ok(())
}

fn open_link(url: &str) {
    if app::opens_in_browser(url) {
        let _ = web::open_browser(url);
    }
}

/// The window is about to close. False keeps it: hidden, while the page holds settings that are not saved, or open
/// until it is clear what should become of them.
fn may_close(app: &AppHandle) -> bool {
    let atlas = app.state::<Atlas>();
    let unsaved = atlas.state.unsaved();
    if atlas.state.cfg().on_close == OnClose::Quit {
        if unsaved {
            quit(app);
        }
        return !unsaved;
    }
    if unsaved && let Some(window) = app.get_webview_window(WINDOW) {
        let _ = window.hide();
    }
    if !atlas.memory.lock().unwrap().told_tray {
        atlas.remember(|m| m.told_tray = true);
        std::thread::spawn(|| {
            MessageDialog::new()
                .set_level(MessageLevel::Info)
                .set_title("Atlas is still running")
                .set_description(
                    "Its icon is next to the clock. From there it opens at once, and it keeps itself up to date.\n\n\
                     To quit Atlas when its window closes, change that under Settings.",
                )
                .show()
        });
    }
    !unsaved
}

/// Does `what`, after asking when that would lose settings the page has not saved.
fn unless_unsaved(app: &AppHandle, what: &'static str, then: impl FnOnce(&AppHandle) + Send + 'static) {
    if !app.state::<Atlas>().state.unsaved() {
        return then(app);
    }
    let app = app.clone();
    std::thread::spawn(move || {
        let (lose, keep) = (format!("{what} without saving"), "Go back".to_string());
        let answer = MessageDialog::new()
            .set_level(MessageLevel::Warning)
            .set_title("Settings are not saved")
            .set_description("The Settings tab has changes that are not saved yet.")
            .set_buttons(MessageButtons::OkCancelCustom(lose.clone(), keep))
            .show();
        if answer == MessageDialogResult::Ok || answer == MessageDialogResult::Custom(lose) {
            then(&app);
        } else {
            open_window(&app, None);
        }
    });
}

fn quit(app: &AppHandle) {
    unless_unsaved(app, "Quit", |app| app.exit(0));
}

/// Starts the program that is in place now, which waits until this one is gone. It comes back at the same view, or in
/// the tray when the window is closed and `show` does not ask for one.
fn restart(app: &AppHandle, show: bool) -> Result<()> {
    let exe = update::remember_exe()?;
    let mut c = Command::new(exe);
    c.arg("--after").current_dir(config::home_dir());
    let window = app.get_webview_window(WINDOW);
    if window.is_none() && !show {
        c.arg("--hidden");
    }
    if let Some(at) = window.and_then(|w| w.url().ok()).and_then(|u| u.fragment().map(str::to_string)) {
        c.args(["--at", &at]);
    }
    let child = c.stdin(Stdio::piped()).stdout(Stdio::null()).stderr(Stdio::null()).spawn();
    // Never dropped: its end of the pipe closes when this process does, which is what the new one waits for.
    std::mem::forget(child.with_context(|| format!("starting {}", exe.display()))?);
    app.exit(0);
    Ok(())
}

/// Takes up an installed version when nobody would notice: the window is closed, and nothing runs.
fn update_while_closed(app: AppHandle) {
    std::thread::spawn(move || {
        loop {
            std::thread::sleep(Duration::from_secs(60));
            // At the start, the version before this one can still be on its way out, and its file in use.
            if let Ok(exe) = update::remember_exe() {
                update::clean_up(exe);
            }
            let state = &app.state::<Atlas>().state;
            if state.installed().is_some()
                && app.get_webview_window(WINDOW).is_none()
                && state.may_restart().is_ok()
                && restart(&app, false).is_ok()
            {
                return;
            }
        }
    });
}

fn tray_menu(app: &AppHandle) -> tauri::Result<Menu<tauri::Wry>> {
    let mut menu = MenuBuilder::new(app).text("open", "Open Atlas").text("index", "Fetch and index").separator();
    if let Some(version) = app.state::<Atlas>().state.installed() {
        menu = menu.item(&MenuItemBuilder::with_id("restart", format!("Restart to update to {version}")).build(app)?);
    }
    menu.text("quit", "Quit Atlas").build()
}

fn make_tray(app: &AppHandle) -> Result<()> {
    TrayIconBuilder::with_id(TRAY)
        .icon(tauri::include_image!("app/icons/tray.png"))
        .tooltip("Atlas")
        .menu(&tray_menu(app)?)
        .show_menu_on_left_click(false)
        .on_tray_icon_event(|tray, event| {
            if let TrayIconEvent::Click { button: MouseButton::Left, button_state: MouseButtonState::Up, .. } = event {
                open_window(tray.app_handle(), None);
            }
        })
        .on_menu_event(|app, event| match event.id().as_ref() {
            "open" => open_window(app, None),
            "index" => fetch_and_index(app),
            "restart" => match app.state::<Atlas>().state.may_restart() {
                Ok(()) => unless_unsaved(app, "Restart", |app| report(restart(app, false))),
                // The page shows the job that is in the way.
                Err(_) => open_window(app, None),
            },
            "quit" => quit(app),
            _ => {}
        })
        .build(app)?;
    Ok(())
}

/// The same as the button in the page. How it goes shows on the tray icon, since the window may be closed.
fn fetch_and_index(app: &AppHandle) {
    let atlas = app.state::<Atlas>();
    let _in = atlas.rt.enter();
    if !web::spawn_index(atlas.state.clone(), true) {
        return;
    }
    let (app, state) = (app.clone(), atlas.state.clone());
    std::thread::spawn(move || {
        let say = |text: &str| {
            if let Some(tray) = app.tray_by_id(TRAY) {
                let _ = tray.set_tooltip(Some(text));
            }
        };
        say("Atlas: fetching and indexing");
        let ok = loop {
            std::thread::sleep(Duration::from_millis(500));
            let job = state.job.lock().unwrap();
            if !job.running {
                break job.ok;
            }
        };
        say(if ok { "Atlas" } else { "Atlas: indexing failed, open it to see why" });
    });
}

fn make_shortcuts(app: &AppHandle) {
    let app = app.clone();
    std::thread::spawn(move || {
        let made = (|| -> Result<()> {
            let start_menu = app.path().data_dir()?.join(r"Microsoft\Windows\Start Menu\Programs");
            shortcuts::create(update::remember_exe()?, &config::home_dir(), &[&start_menu, &app.path().desktop_dir()?])
        })();
        // Tried again at the next start when it failed: without an icon, people would be back at the terminal.
        if made.is_ok() {
            app.state::<Atlas>().remember(|m| m.shortcuts = true);
        }
    });
}
