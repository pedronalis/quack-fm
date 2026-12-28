//! Server address and credential prompt; all work happens outside this widget.
use crate::{deco, theme::Palette};
use egui::{vec2, RichText, TextEdit};

pub struct NetworkPrompt {
    pub title: String,
    pub detail: Option<String>,
    pub text: String,
    pub secret: bool,
    pub save_keyring: bool,
    pub working: bool,
    pub address: bool,
    pub host_key: bool,
    pub host_key_mismatch: bool,
    pub accept_token: Option<String>,
    fresh: bool,
}
pub enum NetworkAction {
    Submit { value: String, save_keyring: bool },
    Cancel,
}
impl NetworkPrompt {
    pub fn address() -> Self {
        Self {
            title: tr!("Connect to server", "Conectar a servidor").into(),
            detail: None,
            text: String::new(),
            secret: false,
            save_keyring: false,
            working: false,
            address: true,
            host_key: false,
            host_key_mismatch: false,
            accept_token: None,
            fresh: true,
        }
    }
    pub fn working() -> Self {
        Self {
            title: tr!("Connecting…", "Conectando…").into(),
            working: true,
            address: false,
            ..Self::address()
        }
    }
    pub fn credential(title: &str, text: String, secret: bool) -> Self {
        Self {
            title: title.into(),
            detail: None,
            text,
            secret,
            save_keyring: false,
            address: false,
            host_key: false,
            host_key_mismatch: false,
            working: false,
            accept_token: None,
            fresh: true,
        }
    }
    pub fn host_key(host: &str, fingerprint: &str) -> Self {
        Self::host_key_with_token(host, fingerprint, None, false)
    }
    pub fn host_key_with_token(host: &str, fingerprint: &str, accept_token: Option<String>, mismatch: bool) -> Self {
        let token = accept_token.filter(|t| !t.trim().is_empty()).unwrap_or_else(|| "yes".into());
        Self {
            title: if mismatch { tr!("SSH key changed", "Chave SSH alterada") } else { tr!("Confirm SSH key", "Confirmar chave SSH") }.into(),
            detail: Some(format!("{host}\n{fingerprint}")),
            text: token.clone(),
            secret: false,
            save_keyring: false,
            address: false,
            host_key: true,
            host_key_mismatch: mismatch,
            working: false,
            accept_token: Some(token),
            fresh: true,
        }
    }
}
pub fn show(
    ctx: &egui::Context,
    palette: &Palette,
    state: &mut NetworkPrompt,
    servers: &[String],
) -> Option<NetworkAction> {
    let (escape, enter) = deco::modal_keys(ctx, "quack-network");
    if escape {
        if state.secret {
            wipe_secret(ctx, state);
        }
        return Some(NetworkAction::Cancel);
    }
    let mut action = None;
    let width = (palette.m.dialog_w - 52.0).min(ctx.content_rect().width() - 60.0);
    egui::Modal::new(egui::Id::unique("quack-network"))
        .backdrop_color(palette.scrim)
        .frame(deco::panel_frame(palette))
        .show(ctx, |ui| {
            ui.set_width(width);
            ui.label(
                RichText::new(&state.title)
                    .font(palette.medium_font(17.0))
                    .color(palette.text),
            );
            ui.add_space(12.0);
            if state.working {
                if ui.ctx().global_style().animation_time == 0.0 {
                    ui.label(
                        RichText::new(tr!("Waiting for the server…", "Aguardando resposta do servidor…"))
                            .font(palette.text_font(13.0))
                            .color(palette.text_secondary),
                    );
                } else {
                    ui.spinner();
                }
            } else if state.host_key {
                if state.host_key_mismatch {
                    ui.label(
                        RichText::new(tr!("Warning: this server's fingerprint has changed since the last connection.", "Atenção: a impressão digital deste servidor mudou desde a última conexão."))
                            .font(palette.text_font(12.5))
                            .color(palette.danger),
                    );
                    ui.add_space(6.0);
                }
                if let Some(detail) = &state.detail {
                    ui.label(
                        RichText::new(detail)
                            .font(palette.mono_font(12.0))
                            .color(palette.text_secondary),
                    );
                }
            } else {
                let response = ui.add(
                    TextEdit::singleline(&mut state.text)
                        .id(egui::Id::unique("quack-network-field"))
                        .password(state.secret)
                        .hint_text(if state.address {
                            tr!("smb://server/folder", "smb://servidor/pasta")
                        } else {
                            ""
                        })
                        .font(palette.text_font(13.0))
                        .desired_width(width),
                );
                if state.fresh {
                    response.request_focus();
                    state.fresh = false;
                }
                if state.secret {
                    ui.add_space(8.0);
                    ui.checkbox(&mut state.save_keyring, tr!("Save password in the keyring", "Salvar senha no chaveiro"));
                }
                if state.address && !servers.is_empty() {
                    ui.add_space(8.0);
                    egui::ScrollArea::vertical()
                        .max_height(160.0)
                        .show(ui, |ui| {
                            for server in servers.iter().take(10) {
                                let (rect, response) = ui.allocate_exact_size(
                                    vec2(width, palette.m.menu_item_h),
                                    egui::Sense::click(),
                                );
                                if response.hovered() {
                                    ui.painter().rect_filled(
                                        rect,
                                        egui::CornerRadius::same(palette.m.item_radius),
                                        palette.hover,
                                    );
                                }
                                deco::label_in(
                                    ui,
                                    rect.shrink2(vec2(8.0, 0.0)),
                                    server,
                                    palette.text_font(13.0),
                                    palette.text_secondary,
                                );
                                if response.clicked() {
                                    state.text = server.clone();
                                }
                                if response.double_clicked() {
                                    action = Some(NetworkAction::Submit {
                                        value: server.clone(),
                                        save_keyring: false,
                                    });
                                }
                            }
                        });
                }
            }
            ui.add_space(14.0);
            ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                let can_submit =
                    !state.working && (!state.address || !state.text.trim().is_empty());
                let primary_label = if state.address {
                    tr!("Connect", "Conectar")
                } else if state.host_key {
                    tr!("Trust and connect", "Confiar e conectar")
                } else {
                    tr!("Continue", "Continuar")
                };
                if !state.working
                    && (ui
                        .add_enabled_ui(can_submit, |ui| {
                            deco::button(ui, palette, primary_label, true)
                        })
                        .inner
                        || (enter && can_submit))
                {
                    let value = if state.host_key {
                        state.accept_token.clone().unwrap_or_else(|| "yes".to_string())
                    } else {
                        std::mem::take(&mut state.text)
                    };
                    action = Some(NetworkAction::Submit {
                        value,
                        save_keyring: state.secret && state.save_keyring,
                    });
                }
                if deco::button(ui, palette, tr!("Cancel", "Cancelar"), false) {
                    action = Some(NetworkAction::Cancel);
                }
            });
        });
    if action.is_some() && state.secret {
        wipe_secret(ctx, state);
    }
    action
}

fn wipe_secret(ctx: &egui::Context, state: &mut NetworkPrompt) {
    // Undo history in egui keeps copies of typed secrets; clear it even on Esc before draw.
    ctx.data_mut(|d| d.remove::<egui::text_edit::TextEditState>(egui::Id::unique("quack-network-field")));
    deco::wipe_secret_field(&mut state.text);
}
