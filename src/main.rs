//! White Hat IQ connector (item 69.3, owner 2026-12-18: "build the connector app … an app version of the chrome extension"): a small app
//! on a person's computer that links it to their White Hat IQ platform — hosted, a company's own, or a local install — so its agents can
//! use the apps the person allows, through the open-source desktop driver it carries. It dials out; nothing has to reach the computer.
//!
//! whiq-connector [--platform URL] [--minimized] [--config FILE] [--driver FILE] [--headless] [--no-browser]
//!   --platform    the address to link to (a local install starts it with its own)
//!   WHIQ_CONNECTOR_LINK (environment, "TOKEN EMAIL"): the link a local install made for the person who pressed "Start" on its own
//!                 /desktop-link page — the platform on this same computer started the app, so no code is typed (item 69.1)
//!   --headless    no window: one line per event on stdout, commands on stdin ("link URL", "stop", "unlink", "reconnect", "choose",
//!                 "remove APP") — for tests and for running it from another program
#![cfg_attr(all(windows, not(debug_assertions)), windows_subsystem = "windows")]

mod config;
mod driver;
mod gate;
mod link;
mod net;
mod state;
mod ui;
#[cfg(windows)]
mod win;

use state::{Cmd, Shared, View};
use std::path::PathBuf;
use tokio::sync::mpsc;

struct Args {
    platform: Option<String>,
    minimized: bool,
    config: Option<PathBuf>,
    driver: Option<PathBuf>,
    headless: bool,
    no_browser: bool,
}

fn args() -> Result<Args, String> {
    let mut a = Args { platform: None, minimized: false, config: None, driver: None, headless: false, no_browser: false };
    let mut it = std::env::args().skip(1);
    while let Some(x) = it.next() {
        match x.as_str() {
            "--platform" => a.platform = Some(it.next().ok_or("--platform needs an address")?),
            "--config" => a.config = Some(it.next().ok_or("--config needs a file")?.into()),
            "--driver" => a.driver = Some(it.next().ok_or("--driver needs a file")?.into()),
            "--minimized" => a.minimized = true,
            "--headless" => a.headless = true,
            "--no-browser" => a.no_browser = true,
            "--version" => {
                println!("whiq-connector {}", env!("CARGO_PKG_VERSION"));
                std::process::exit(0);
            }
            other => return Err(format!("unknown argument {other}")),
        }
    }
    Ok(a)
}

fn main() {
    let a = match args() {
        Ok(a) => a,
        Err(e) => {
            eprintln!("whiq-connector: {e}");
            std::process::exit(2);
        }
    };
    // one connector per signed-in user: a second one would fight the first over the link and its settings file. Exit code 3 tells the
    // platform that started it (a local install) that one already runs.
    #[cfg(windows)]
    if !a.headless && win::already_running() {
        win::message("White Hat IQ connector", "The White Hat IQ connector is already running on this computer: its window is in the taskbar.");
        std::process::exit(3);
    }
    let Some(home) = config::home() else {
        eprintln!("whiq-connector: this Windows account has no settings folder (APPDATA is not set), so the connector cannot keep its link");
        std::process::exit(2);
    };
    let config_path = a.config.clone().unwrap_or_else(|| home.join("config.json"));
    let (mut cfg, unreadable) = config::load(&config_path);
    // the link a local install made when the person pressed "Start" on its page: this platform, this person (item 69.1); it is read
    // once and taken out of the environment, so the desktop driver this app starts never sees it
    let given = std::env::var("WHIQ_CONNECTOR_LINK").ok();
    std::env::remove_var("WHIQ_CONNECTOR_LINK");
    match (&a.platform, given.as_deref().and_then(|g| g.trim().split_once(' '))) {
        (Some(p), Some((token, email))) => {
            cfg.platform = p.trim().trim_end_matches('/').to_string();
            cfg.token = token.to_string();
            cfg.email = email.trim().to_string();
            // a save that fails is said in the window by the first save of the run (link::run), and the link holds until the app closes
            let _ = config::save(&config_path, &cfg);
        }
        // a platform given on the command line fills an empty address (a local install's own); a linked computer keeps its link
        (Some(p), None) if cfg.platform.is_empty() => {
            cfg.platform = p.trim().trim_end_matches('/').to_string();
        }
        (None, Some(_)) => eprintln!("whiq-connector: WHIQ_CONNECTOR_LINK was given without --platform: it is not used"),
        _ => {}
    }
    let shared = Shared::new(View { platform: cfg.platform.clone(), problem: unreadable.unwrap_or_default(), ..View::default() });
    let (tx, rx) = mpsc::unbounded_channel::<Cmd>();
    let opts = link::Opts {
        config_path,
        driver_path: a.driver.clone().unwrap_or_else(driver::default_path),
        driver_home: home.join("driver-data"),
        open_browser: !a.no_browser && !a.headless,
        print: a.headless,
    };
    if a.headless {
        let rt = tokio::runtime::Runtime::new().expect("a runtime");
        rt.block_on(async move {
            let tx2 = tx.clone();
            tokio::spawn(async move {
                use tokio::io::AsyncBufReadExt;
                let mut lines = tokio::io::BufReader::new(tokio::io::stdin()).lines();
                while let Ok(Some(l)) = lines.next_line().await {
                    let mut w = l.splitn(2, ' ');
                    let c = match (w.next().unwrap_or(""), w.next().unwrap_or("").trim()) {
                        ("link", url) => Cmd::Link(url.to_string()),
                        ("stop", _) => Cmd::Stop,
                        ("unlink", _) => Cmd::Unlink,
                        ("reconnect", _) => Cmd::ReconnectNow,
                        ("choose", _) => Cmd::Choose,
                        ("remove", app) => Cmd::RemoveAlways(app.to_lowercase()),
                        _ => continue,
                    };
                    let _ = tx2.send(c);
                }
            });
            link::run(opts, shared, rx, cfg).await;
        });
        return;
    }
    let rt = tokio::runtime::Runtime::new().expect("a runtime");
    let shared2 = shared.clone();
    std::thread::spawn(move || rt.block_on(link::run(opts, shared2, rx, cfg)));
    let native = eframe::NativeOptions {
        viewport: eframe::egui::ViewportBuilder::default().with_title("White Hat IQ connector").with_inner_size([420.0, 460.0]),
        ..Default::default()
    };
    let shown = eframe::run_native("White Hat IQ connector", native, Box::new(move |cc| {
        if a.minimized {
            cc.egui_ctx.send_viewport_cmd(eframe::egui::ViewportCommand::Minimized(true));
        }
        Ok(Box::new(ui::App::new(cc, shared, tx)))
    }));
    // no window, no Stop: the connector does not run without one (it ends, and says why — a window app has no console)
    if let Err(e) = shown {
        let why = format!("The White Hat IQ connector could not open its window ({e}), so it does not run: without its window there is no Stop. On a virtual machine or a remote desktop with no graphics driver, ask IT to enable one.");
        #[cfg(windows)]
        win::message("White Hat IQ connector", &why);
        eprintln!("whiq-connector: {why}");
        std::process::exit(1);
    }
}
