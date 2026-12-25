//! The connector's window: link this computer (type the code it shows on the platform's page), the apps the person always allows (to
//! remove), and — while an agent works here — a bar kept above other windows with Stop (item 69.3). Muted greys, round corners (the
//! design language).

use crate::state::{Cmd, Shared};
use eframe::egui::{self, Color32, RichText, Rounding};
use tokio::sync::mpsc;

pub struct App {
    shared: Shared,
    cmds: mpsc::UnboundedSender<Cmd>,
    address: String,
    was_working: bool,
    /// The last time the chat's link asked the window to come to the front (View::raise).
    raised: u64,
}

impl App {
    pub fn new(
        cc: &eframe::CreationContext<'_>,
        shared: Shared,
        cmds: mpsc::UnboundedSender<Cmd>,
    ) -> App {
        let ctx = cc.egui_ctx.clone();
        if let Ok(mut r) = shared.repaint.lock() {
            *r = Some(Box::new(move || ctx.request_repaint()));
        }
        let mut style = (*cc.egui_ctx.style()).clone();
        style.visuals.widgets.inactive.rounding = Rounding::same(10.0);
        style.visuals.widgets.hovered.rounding = Rounding::same(10.0);
        style.visuals.widgets.active.rounding = Rounding::same(10.0);
        style.visuals.window_rounding = Rounding::same(16.0);
        cc.egui_ctx.set_style(style);
        let v = shared.get();
        App {
            shared,
            cmds,
            address: v.platform,
            was_working: false,
            raised: 0,
        }
    }
    fn send(&self, c: Cmd) {
        let _ = self.cmds.send(c);
    }
}

fn card(ui: &mut egui::Ui, add: impl FnOnce(&mut egui::Ui)) {
    egui::Frame::none()
        .stroke(egui::Stroke::new(
            1.0_f32,
            ui.visuals().widgets.noninteractive.bg_stroke.color,
        ))
        .rounding(Rounding::same(14.0))
        .inner_margin(egui::Margin::same(12.0))
        .show(ui, add);
    ui.add_space(8.0);
}

impl eframe::App for App {
    fn update(&mut self, ctx: &egui::Context, frame: &mut eframe::Frame) {
        let v = self.shared.get();
        // the chat's "Open the connector" reached this window: shown and brought to the front (the browser let it)
        if v.raise != self.raised {
            self.raised = v.raise;
            ctx.send_viewport_cmd(egui::ViewportCommand::Minimized(false));
            ctx.send_viewport_cmd(egui::ViewportCommand::Focus);
        }
        let working = !v.working.is_empty();
        if working != self.was_working {
            // while an agent works: shown and above other windows, never taking the focus from the person's app (a restore through
            // the window toolkit would activate it, and the agent's typing could land here)
            #[cfg(windows)]
            {
                use raw_window_handle::{HasWindowHandle, RawWindowHandle};
                if let Ok(h) = frame.window_handle() {
                    if let RawWindowHandle::Win32(w) = h.as_raw() {
                        crate::win::bring_forward(w.hwnd.get() as _, working);
                    }
                }
            }
            #[cfg(not(windows))]
            {
                let _ = frame;
                ctx.send_viewport_cmd(egui::ViewportCommand::WindowLevel(if working {
                    egui::WindowLevel::AlwaysOnTop
                } else {
                    egui::WindowLevel::Normal
                }));
            }
            self.was_working = working;
        }
        egui::CentralPanel::default().show(ctx, |ui| {
            ui.heading("White Hat IQ connector");
            ui.add_space(6.0);
            if working {
                card(ui, |ui| {
                    ui.label(RichText::new("An agent is working on this computer").strong());
                    if !v.acting_in.is_empty() {
                        ui.label(format!("In: {}", v.acting_in));
                    }
                    ui.add_space(4.0);
                    if ui.add(egui::Button::new(RichText::new("Stop").strong()).min_size(egui::vec2(120.0, 32.0))).clicked() {
                        self.send(Cmd::Stop);
                    }
                });
            }
            if v.ask {
                card(ui, |ui| {
                    ui.label("Several of your computers are connected. Should the agents use this one?");
                    if ui.button("Use this computer").clicked() {
                        self.send(Cmd::Choose);
                    }
                });
            }
            if let Some(p) = &v.offer {
                card(ui, |ui| {
                    ui.label(RichText::new(format!("Link this computer to {p}?")).strong());
                    if v.linked && !v.platform.is_empty() {
                        ui.label(format!("It is linked to {} now: that link is removed.", v.platform));
                    }
                    ui.label(RichText::new("Only if you pressed \"Open the connector\" in your own White Hat IQ chat. Its agents can then ask to use the apps you allow here.").small());
                    ui.horizontal(|ui| {
                        if ui.button(RichText::new("Link").strong()).clicked() {
                            self.send(Cmd::AcceptOffer(p.clone()));
                        }
                        if ui.button("Cancel").clicked() {
                            self.send(Cmd::DeclineOffer);
                        }
                    });
                });
            }
            if let Some(code) = &v.code {
                card(ui, |ui| {
                    ui.label(if v.code_in_chat {
                        "Type this code in your White Hat IQ chat, on the card \"Link your computer\", then press Allow:"
                    } else {
                        "Type this code on the platform's page, then press Allow:"
                    });
                    ui.label(RichText::new(code).monospace().size(30.0).strong());
                    ui.label(RichText::new(format!("The page: {}", v.code_page)).small());
                    ui.label(RichText::new("Only you should see this code — never send it to anyone.").small());
                    ui.horizontal(|ui| {
                        if ui.button(if v.code_in_chat { "Open the platform's page" } else { "Open the page again" }).clicked() {
                            self.send(Cmd::OpenCodePage);
                        }
                        if ui.button("Cancel").clicked() {
                            self.send(Cmd::CancelLink);
                        }
                    });
                });
            } else if !v.linked {
                card(ui, |ui| {
                    ui.label(RichText::new("Link this computer").strong());
                    ui.label("Let White Hat IQ's agents use the apps you allow on this computer. Type the address you open White Hat IQ at:");
                    ui.text_edit_singleline(&mut self.address);
                    if ui.button("Link").clicked() && !self.address.trim().is_empty() {
                        self.send(Cmd::Link(self.address.clone()));
                    }
                });
            } else {
                card(ui, |ui| {
                    ui.label(format!("Linked to {} as {}", v.platform, if v.email.is_empty() { "you" } else { &v.email }));
                    ui.label(RichText::new(&v.status).color(if v.connected { ui.visuals().text_color() } else { Color32::GRAY }));
                    ui.horizontal(|ui| {
                        if !v.connected && ui.button("Reconnect now").clicked() {
                            self.send(Cmd::ReconnectNow);
                        }
                        if ui.button("Unlink this computer").clicked() {
                            self.send(Cmd::Unlink);
                        }
                    });
                });
                card(ui, |ui| {
                    ui.label(RichText::new("Apps the agent may always use here").strong());
                    if v.always.is_empty() {
                        ui.label(RichText::new("None. The agent asks in the chat before it uses an app.").small());
                    }
                    for a in &v.always {
                        ui.horizontal(|ui| {
                            ui.label(format!("{} ({})", a.name, a.app));
                            if ui.small_button("Remove").clicked() {
                                self.send(Cmd::RemoveAlways(a.app.clone()));
                            }
                        });
                    }
                });
                if cfg!(windows) {
                    let mut on = v.start_with_windows;
                    if ui.checkbox(&mut on, "Start with Windows").changed() {
                        self.send(Cmd::StartWithWindows(on));
                    }
                }
            }
            if !v.problem.is_empty() {
                ui.add_space(4.0);
                ui.label(RichText::new(&v.problem).small());
            }
        });
    }
}
