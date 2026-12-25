//! White Hat IQ connector (item 69.3, owner 2026-12-18: "build the connector app … an app version of the chrome extension"): a small app
//! on a person's computer that links it to their White Hat IQ platform — hosted, a company's own, or a local install — so its agents can
//! use the apps the person allows, through the open-source desktop driver it carries. It dials out; nothing has to reach the computer.
//!
//! whiq-connector [--] whiq-connector://link?platform=URL   (alone)
//! whiq-connector [--platform URL] [--minimized] [--config FILE] [--driver FILE] [--headless] [--no-browser]
//!   whiq-connector://link?platform=URL   the chat's "Open the connector" (item 69.4, registered by the installer): the window asks
//!                 "Link this computer to …?" and the code it then shows is typed on the chat's card; a connector already running is
//!                 handed it instead (handoff.rs)
//!   --platform    the address to link to (a local install starts it with its own)
//!   WHIQ_CONNECTOR_LINK (environment, "TOKEN EMAIL"): the link a local install made for the person who pressed "Start" on its own
//!                 /desktop-link page — the platform on this same computer started the app, so no code is typed (item 69.1)
//!   --headless    no window: one line per event on stdout, commands on stdin ("link URL", "offer LINK", "accept", "decline", "stop",
//!                 "unlink", "reconnect", "choose", "remove APP") — for tests and for running it from another program
#![cfg_attr(all(windows, not(debug_assertions)), windows_subsystem = "windows")]

mod config;
mod driver;
mod gate;
mod handoff;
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
    /// The chat's link (whiq-connector://link?platform=…), as the platform's origin.
    offer: Option<String>,
    platform: Option<String>,
    minimized: bool,
    config: Option<PathBuf>,
    driver: Option<PathBuf>,
    headless: bool,
    no_browser: bool,
}

fn args() -> Result<Args, String> {
    parse(std::env::args().skip(1).collect())
}

fn is_link(x: &str) -> bool {
    x.to_ascii_lowercase().starts_with("whiq-connector:")
}

fn parse(v: Vec<String>) -> Result<Args, String> {
    let mut a = Args {
        offer: None,
        platform: None,
        minimized: false,
        config: None,
        driver: None,
        headless: false,
        no_browser: false,
    };
    // A chat's link opens the connector alone: the installer registers `"…whiq-connector.exe" -- "%1"`, so whatever a page puts in
    // the link stays one argument after `--` — and a link beside any other argument (another driver, another settings file) is refused.
    if v.iter().any(|x| x == "--" || is_link(x)) {
        let link = match v.as_slice() {
            [d, l] if d == "--" && is_link(l) => l,
            [l] if is_link(l) => l,
            _ => return Err(format!("a whiq-connector link opens the connector alone, and this one came with other arguments ({}) — refused, as a page may have tried to slip options in with it. Press \"Open the connector\" in the chat again", v.len())),
        };
        a.offer = Some(handoff::platform_of(link)?);
        return Ok(a);
    }
    let mut it = v.into_iter();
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
            // started from a link in the browser, the person sees it (a window app has no console)
            #[cfg(windows)]
            win::message(
                "White Hat IQ connector",
                &format!("The connector was not started: {e}."),
            );
            eprintln!("whiq-connector: {e}");
            std::process::exit(2);
        }
    };
    // one connector per signed-in user: a second one would fight the first over the link and its settings file. Exit code 3 tells the
    // platform that started it (a local install) that one already runs. The chat's link is handed to the running one instead.
    #[cfg(windows)]
    if !a.headless && win::already_running() {
        if let Some(p) = &a.offer {
            match handoff::forward(p) {
                Ok(()) => std::process::exit(0),
                Err(e) => {
                    win::message("White Hat IQ connector", &format!("The White Hat IQ connector is already running, and the chat's link could not reach it ({e}). Close the connector (its window is in the taskbar), then press \"Open the connector\" in the chat again."));
                    std::process::exit(3);
                }
            }
        }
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
    match (
        &a.platform,
        given.as_deref().and_then(|g| g.trim().split_once(' ')),
    ) {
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
        (None, Some(_)) => eprintln!(
            "whiq-connector: WHIQ_CONNECTOR_LINK was given without --platform: it is not used"
        ),
        _ => {}
    }
    let shared = Shared::new(View {
        platform: cfg.platform.clone(),
        problem: unreadable.unwrap_or_default(),
        ..View::default()
    });
    let (tx, rx) = mpsc::unbounded_channel::<Cmd>();
    if let Some(p) = &a.offer {
        let _ = tx.send(Cmd::Offer(p.clone()));
    }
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
            let offered = shared.clone();
            tokio::spawn(async move {
                use tokio::io::AsyncBufReadExt;
                let mut lines = tokio::io::BufReader::new(tokio::io::stdin()).lines();
                while let Ok(Some(l)) = lines.next_line().await {
                    let mut w = l.splitn(2, ' ');
                    let c = match (w.next().unwrap_or(""), w.next().unwrap_or("").trim()) {
                        ("link", url) => Cmd::Link(url.to_string()),
                        ("offer", link) => match handoff::platform_of(link) {
                            Ok(p) => Cmd::Offer(p),
                            Err(e) => {
                                println!("REFUSED {e}");
                                continue;
                            }
                        },
                        ("accept", _) => match offered.get().offer {
                            Some(p) => Cmd::AcceptOffer(p),
                            None => {
                                println!("REFUSED no link is offered: nothing to accept");
                                continue;
                            }
                        },
                        ("decline", _) => Cmd::DeclineOffer,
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
    // the chat's later links reach this connector (handoff.rs)
    #[cfg(windows)]
    rt.spawn(handoff::serve(tx.clone(), shared.clone()));
    std::thread::spawn(move || rt.block_on(link::run(opts, shared2, rx, cfg)));
    let native = eframe::NativeOptions {
        viewport: eframe::egui::ViewportBuilder::default()
            .with_title("White Hat IQ connector")
            .with_inner_size([420.0, 460.0]),
        ..Default::default()
    };
    let shown = eframe::run_native(
        "White Hat IQ connector",
        native,
        Box::new(move |cc| {
            if a.minimized {
                cc.egui_ctx
                    .send_viewport_cmd(eframe::egui::ViewportCommand::Minimized(true));
            }
            Ok(Box::new(ui::App::new(cc, shared, tx)))
        }),
    );
    // no window, no Stop: the connector does not run without one (it ends, and says why — a window app has no console)
    if let Err(e) = shown {
        let why = format!("The White Hat IQ connector could not open its window ({e}), so it does not run: without its window there is no Stop. On a virtual machine or a remote desktop with no graphics driver, ask IT to enable one.");
        #[cfg(windows)]
        win::message("White Hat IQ connector", &why);
        eprintln!("whiq-connector: {why}");
        std::process::exit(1);
    }
}

#[cfg(test)]
mod tests {
    use super::parse;
    fn v(x: &[&str]) -> Vec<String> {
        x.iter().map(|s| s.to_string()).collect()
    }
    const LINK: &str = "whiq-connector://link?platform=https%3A%2F%2Fapp.example.com";

    #[test]
    fn a_link_opens_the_connector_alone() {
        assert_eq!(
            parse(v(&["--", LINK])).unwrap().offer.as_deref(),
            Some("https://app.example.com")
        );
        assert_eq!(
            parse(v(&[LINK])).unwrap().offer.as_deref(),
            Some("https://app.example.com")
        );
        // what a crafted link could add, after `--` or around the link: refused, nothing taken from it
        for bad in [
            vec!["--", LINK, "--driver", "C:\\x.exe"],
            vec!["--", LINK, "--config", "x.json"],
            vec![LINK, "--driver", "x"],
            vec!["--driver", "x", LINK],
            vec!["--", "--driver", "x"],
            vec!["--"],
        ] {
            let e = parse(v(&bad)).err().unwrap_or_default();
            assert!(e.contains("opens the connector alone"), "{bad:?}: {e}");
        }
        // the options of a start by hand still work
        let a = parse(v(&["--platform", "https://a.b", "--minimized"])).unwrap();
        assert!(a.offer.is_none() && a.minimized && a.platform.as_deref() == Some("https://a.b"));
    }
}
