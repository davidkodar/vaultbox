//! Provider connection presentation; authentication and save eligibility live in Wizard.
use crate::onboarding::{PROVIDERS, Phase, Provider, Wizard};
use eframe::egui::{self, RichText};
#[derive(Default)]
pub struct Outcome {
    pub close: bool,
    pub import: bool,
    pub add: bool,
    pub protection: bool,
    pub local: bool,
    pub network: bool,
}
fn card(ui: &mut egui::Ui, draw: impl FnOnce(&mut egui::Ui)) {
    egui::Frame::group(ui.style())
        .rounding(10.)
        .inner_margin(14.)
        .show(ui, draw);
}
fn field(ui: &mut egui::Ui, label: &str, text: &mut String) {
    ui.label(label);
    ui.add(egui::TextEdit::singleline(text).desired_width(f32::INFINITY));
}
fn storage(ui: &mut egui::Ui, wizard: &Wizard) {
    ui.strong("Credential storage");
    ui.label("Cloud passwords, tokens and connection secrets are encrypted together in Vaultbox's local credential store. The unlock key is kept in memory for the session, or in the desktop keyring when you choose to remember it.");
    if PROVIDERS[wizard.provider].backend == "iclouddrive" {
        ui.label("The iCloud connector retains your Apple Account password inside this encrypted configuration. It still needs the password to establish sessions.");
    }
    if let Some(path) = &wizard.config_path {
        ui.label(path.display().to_string());
    }
    ui.small("Recovery requires the credential-store recovery passphrase and both store files. Backup repository passwords remain separate. Existing imported credential copies are not automatically removed.");
}
fn permissions(ui: &mut egui::Ui, provider: Provider, wizard: &mut Wizard) {
    if wizard.renewal {
        ui.label("Reconnect to the same account and drive. Existing provider options are preserved; only the refreshed authorization token is saved.");
    } else if provider.backend == "drive" {
        ui.strong("Choose Google Drive access");
        ui.radio_value(
            &mut wizard.read_only,
            true,
            "Browse and download · read only",
        );
        ui.radio_value(
            &mut wizard.read_only,
            false,
            "Manage files · read, upload, change and delete",
        );
        ui.small("Read-only access cannot upload backups or write to a mounted drive. Google shows the requested permissions before you authorize.");
    } else if provider.oauth() {
        ui.label("Read the provider's consent screen before approving. Access may include reading, uploading, changing and deleting files, and remaining signed in for background jobs.");
        ui.small("The provider and its rclone connector determine the available permissions. Vaultbox does not promise folder-only access.");
    }
}
fn introduction(ui: &mut egui::Ui, wizard: &mut Wizard) {
    if !wizard.renewal {
        ui.label("Choose your storage");
        let columns = ((ui.available_width() / 220.).floor() as usize).clamp(1, 3);
        let width = (ui.available_width() - (columns - 1) as f32 * 8.) / columns as f32;
        egui::Grid::new("connection-provider-grid")
            .num_columns(columns)
            .spacing([8., 8.])
            .show(ui, |ui| {
                for (index, provider) in PROVIDERS.iter().enumerate() {
                    let text = format!("{}\n{}", provider.name, provider.authorization());
                    let brand = crate::provider_logo::Brand::from_backend(provider.backend)
                        .or_else(|| crate::provider_logo::Brand::from_name(provider.name));
                    let button = if let Some(brand) = brand {
                        egui::Button::image_and_text(brand.image(ui.ctx(), 24.), text)
                    } else {
                        egui::Button::new(text)
                    };
                    if ui
                        .add_sized([width, 58.], button.selected(index == wizard.provider))
                        .clicked()
                    {
                        wizard.provider = index;
                        wizard.name = provider.name.into();
                        wizard.read_only = true;
                        wizard.storage_ack = false;
                        wizard.icloud_consent = false;
                        wizard.account_confirmed = false;
                        wizard.error = None;
                        wizard.port = if provider.name == "Hetzner Storage Box" {
                            "23"
                        } else {
                            "22"
                        }
                        .into();
                    }
                    if index % columns == columns - 1 {
                        ui.end_row();
                    }
                }
            });
        ui.add_space(12.);
    }
    let provider = PROVIDERS[wizard.provider];
    if !crate::cloud_store::enabled() {
        ui.colored_label(
            ui.visuals().warn_fg_color,
            "Before signing in, set up protection for connection credentials saved on this computer. Your selected provider stays here while you do this.",
        );
    }
    card(ui, |ui| {
        ui.horizontal(|ui| {
            crate::design::icon(
                ui,
                egui::Rect::from_min_size(ui.cursor().min, egui::vec2(24., 24.)),
                crate::design::Icon::Shield,
                ui.visuals().text_color(),
            );
            ui.add_space(32.);
            ui.heading(provider.authorization());
        });
        if provider.oauth() {
            ui.label("Sign in on the provider's website in your browser. The provider handles your password and verification; you choose what access to allow.");
            ui.collapsing("How authorization works", |ui| {
                ui.label("The consent screen may name rclone, the connector used by Vaultbox. The provider grants an access token instead of sharing your account password. Tokens grant file access and must also be protected.");
                ui.label("You can revoke access in the provider's account settings. No Vaultbox server receives your credentials.");
            });
        } else if provider.backend == "iclouddrive" {
            ui.label("Connect using your Apple Account and verification code. Authentication is handled locally through rclone.");
            ui.collapsing("How iCloud sign-in works", |ui| {
                ui.label("This connector uses your Apple Account password and two-factor authentication, not a browser OAuth flow. App-specific passwords are not supported. Your credentials are passed locally to rclone for authentication with Apple; no Vaultbox server receives them.");
                ui.hyperlink_to("iCloud connection requirements",provider.url);
            });
            ui.label("Your Apple Account password will be retained inside Vaultbox’s encrypted credential store. Review Credential storage and privacy below before continuing.");
            ui.checkbox(
                &mut wizard.icloud_consent,
                "Allow Vaultbox to pass my Apple sign-in credentials to the local connector",
            );
        } else {
            ui.label(provider.guide);
        }
        permissions(ui, provider, wizard);
    });
    ui.add_space(10.);
    if !wizard.renewal {
        field(ui, "Name in Vaultbox", &mut wizard.name);
        if provider.backend == "sftp" {
            ui.columns(2, |cols| {
                field(&mut cols[0], "Server hostname", &mut wizard.host);
                field(&mut cols[1], "SSH port", &mut wizard.port);
            });
            ui.columns(2, |cols| {
                field(&mut cols[0], "Username", &mut wizard.user);
                field(&mut cols[1], "Existing SSH key path", &mut wizard.key_file);
            });
            field(ui, "Verified server public key", &mut wizard.host_key);
            ui.small("Get the full server public key from a trusted provider source. Encrypted private keys should be unlocked in ssh-agent.");
        }
        ui.collapsing("Advanced connection settings", |ui| {
            field(ui, "Unique rclone connection name", &mut wizard.remote);
        });
    }
    ui.collapsing("Credential storage and privacy", |ui| storage(ui, wizard));
    ui.add_space(10.);
}
fn question(ui: &mut egui::Ui, wizard: &mut Wizard) {
    let provider = PROVIDERS[wizard.provider];
    if wizard.busy() {
        card(ui, |ui| {
            ui.horizontal(|ui| {
                ui.spinner();
                ui.strong(if provider.oauth() {
                    "Waiting for browser authorization"
                } else {
                    "Connecting securely"
                });
            });
            ui.label(if provider.oauth() {"Complete sign-in and consent in your browser, then return here. You can cancel below; sign-in times out after five minutes."} else {"Waiting for the provider to respond. You can cancel this connection attempt below."});
            if let Some(url) = &wizard.browser_url {
                ui.hyperlink_to("Open sign-in in browser again", url);
            } else if provider.oauth() {
                ui.small("If no browser opens, wait for the sign-in link or cancel and retry. An existing rclone connection can also be imported.");
            }
        });
        return;
    }
    if let Some(step) = wizard.step().cloned() {
        if !step.error.is_empty() {
            ui.colored_label(ui.visuals().error_fg_color, &step.error);
        }
        if let Some(q) = step.option {
            if !provider.allows_question(&q) {
                card(ui, |ui| {
                    ui.heading("Browser sign-in required");
                    ui.label("The connector requested a password or token field. Vaultbox does not collect these for this provider. Cancel, check your browser setup and retry, or import a connection configured with rclone.");
                    ui.hyperlink_to("Provider setup help", provider.url);
                });
            } else if q.name == "config_is_local" && provider.oauth() {
                ui.heading("Authorize in your browser");
                if ui.button("Open provider sign-in").clicked() {
                    wizard.answer = "true".into();
                    wizard.submit();
                }
            } else {
                let sensitive = q.is_password
                    || q.sensitive
                    || ["password", "secret", "token", "key"]
                        .iter()
                        .any(|key| q.name.to_lowercase().contains(key));
                ui.heading(if sensitive {
                    "Enter the connection credential".to_owned()
                } else {
                    match q.name.as_str() {
                        "config_driveid" | "config_drive_id" => "Choose your drive".into(),
                        "config_type" => "Choose your storage type".into(),
                        "config_team_drive" | "config_team_drive_id" => {
                            "Choose a shared drive".into()
                        }
                        "url" => "Server address".into(),
                        "user" => "Account username".into(),
                        _ => q.name.trim_start_matches("config_").replace('_', " "),
                    }
                });
                ui.label(&q.help);
                if sensitive {
                    ui.label(if provider.backend=="iclouddrive" {"Requested by the local iCloud connector to authenticate with Apple. Enter the credential requested above; approve sign-in on your trusted device when asked.".into()} else {format!("Requested by {} through rclone to authenticate this connection. Use a dedicated app password or restricted access key, not your main account password.",provider.name)});
                }
                if q.exclusive && !q.examples.is_empty() {
                    for example in &q.examples {
                        ui.radio_value(&mut wizard.answer, example.value.clone(), &example.help);
                    }
                } else {
                    let response = if sensitive {
                        crate::password_prompt::field(
                            ui,
                            ("provider-secret", &q.name),
                            "Connection credential",
                            "Enter the requested password or access key",
                            &mut wizard.answer,
                            true,
                        )
                    } else {
                        ui.add(
                            egui::TextEdit::singleline(&mut wizard.answer)
                                .hint_text("Enter value")
                                .desired_width(f32::INFINITY),
                        )
                    };
                    if sensitive {
                        response.on_hover_text("This value is passed locally to rclone and is excluded from Activity history.");
                    }
                    if !q.examples.is_empty() {
                        ui.collapsing("Suggested values", |ui| {
                            for example in &q.examples {
                                if ui.button(&example.help).clicked() {
                                    wizard.answer = example.value.clone();
                                }
                            }
                        });
                    }
                }
                if ui
                    .add_enabled(wizard.can_submit(), egui::Button::new("Continue"))
                    .clicked()
                {
                    wizard.submit();
                }
            }
        }
    }
}
pub fn show(ctx: &egui::Context, wizard: &mut Wizard, can_add: bool) -> Outcome {
    let mut result = Outcome::default();
    crate::dialog::window(ctx, if wizard.renewal {"Reconnect cloud account"} else {"Connect your storage"})
        .default_width(740.)
        .max_width((ctx.screen_rect().width()-48.).clamp(260.,740.)).resizable(false).show(ctx,|ui| {
            ui.set_max_width(740.);
            ui.style_mut().wrap_mode=Some(egui::TextWrapMode::Wrap);
            let phase=wizard.phase();
            let current=match phase {Phase::Choose=>0,Phase::Configure=>1,Phase::Verify=>2,Phase::Connect=>3,Phase::Saved=>4};
            ui.strong(format!("Step {} of 5 · {}", current + 1, match phase {
                Phase::Choose => "Choose your storage",
                Phase::Configure => "Sign in or configure access",
                Phase::Verify => "Check storage access",
                Phase::Connect => "Review and save credentials",
                Phase::Saved => if wizard.renewal { "Reconnection complete" } else { "Add storage to Vaultbox" },
            }));
            ui.horizontal_wrapped(|ui| {for (index,label) in ["Choose","Sign in","Check","Save","Finish"].iter().enumerate() {
                let text=format!("{}  {}",index+1,label);
                ui.label(if index==current {RichText::new(text).strong().color(ui.visuals().hyperlink_color)} else {RichText::new(text).weak()}); ui.add_space(12.);
            }});
            ui.separator();
            if phase != Phase::Choose {
                let provider = PROVIDERS[wizard.provider];
                ui.horizontal_wrapped(|ui| {
                    if let Some(brand) = crate::provider_logo::Brand::from_backend(provider.backend).or_else(|| crate::provider_logo::Brand::from_name(provider.name)) { brand.show(ui, 24.); }
                    ui.strong(provider.name);
                    ui.label(&wizard.name);
                });
                ui.add_space(8.);
            }
            egui::ScrollArea::vertical().id_salt("connection-content").max_height((ctx.screen_rect().height()-360.).clamp(120.,560.)).show(ui,|ui| {
                match phase {
                    Phase::Choose=>introduction(ui,wizard),
                    Phase::Configure=>question(ui,wizard),
                    Phase::Verify=>{
                        card(ui,|ui| { ui.heading("Sign-in complete. Check storage access."); ui.label("Vaultbox will try to list folders. This check does not upload, delete or encrypt files."); });
                        if ui.add_enabled(wizard.can_verify(),egui::Button::new("Check connection")).clicked(){wizard.verify();}
                        if wizard.busy(){ui.horizontal(|ui|{ui.spinner();ui.label("Checking read access…");});}
                    },
                    Phase::Connect=>{
                        card(ui,|ui| {ui.heading("Connection checked"); ui.label(format!("{} · {}",wizard.name,PROVIDERS[wizard.provider].name));ui.label(format!("Connection: {}",wizard.remote));
                            ui.small("Read access succeeded. This does not independently prove account identity, write access or backup recoverability.");});
                        if PROVIDERS[wizard.provider].oauth(){ui.checkbox(&mut wizard.account_confirmed,"I checked the account and selected storage in the provider sign-in flow");}
                        if wizard.renewal {ui.checkbox(&mut wizard.same_account,"This is the original account and drive");}
                        ui.add_space(10.);card(ui,|ui|storage(ui,wizard));
                        ui.checkbox(&mut wizard.storage_ack,"I understand where this connection's credentials will be stored");
                        ui.small("Connecting does not encrypt your cloud files. You can set up encrypted files or backups after adding the connection.");
                        if let Some(path)=wizard.config_path.clone() && ui.add_enabled(wizard.can_save(),egui::Button::new(if wizard.renewal {"Save renewed authorization"}else{"Save connection"})).clicked(){wizard.save(path);}
                    },
                    Phase::Saved=>{
                        card(ui,|ui|{ui.heading(if wizard.renewal {"Account reconnected"} else {"Connection saved · Ready to add"});ui.label(&wizard.name);ui.label("Authorization is saved locally. You remain in control of access through the provider's account settings.");});
                        if !wizard.renewal && ui.add_enabled_ui(can_add, |ui| crate::design::primary(ui, "Add storage and open overview")).inner.clicked(){result.add=true;}
                        if !wizard.renewal { ui.label("This adds the provider to your sidebar. You can then browse files or set up encrypted backups."); }
                        if !wizard.renewal {ui.small("If you close now, the saved connection remains available to import later.");}
                    }
                }
                if let Some(error)=&wizard.error {ui.add_space(10.);ui.colored_label(ui.visuals().error_fg_color,error);}
            });
            ui.separator();
            ui.horizontal_wrapped(|ui| {

                let provider=PROVIDERS[wizard.provider];
                if phase != Phase::Choose && crate::cloud_store::waiting() && !wizard.busy() && ui.button("Unlock connection credentials").clicked(){result.protection=true;}
                if phase==Phase::Choose {
                    let needs_setup = !crate::cloud_store::enabled();
                    let needs_unlock = !needs_setup && !crate::cloud_store::unlocked();
                    let label = if needs_setup { "Set up protection".into() } else if needs_unlock { "Unlock connection credentials".into() } else if provider.oauth(){format!("Continue with {}",match provider.backend {"drive"=>"Google","onedrive"=>"Microsoft",_=>"Dropbox"})}else{"Continue setup".into()};
                    let allowed = needs_setup || needs_unlock || provider.backend!="iclouddrive" || wizard.icloud_consent;
                    if ui.add_enabled(allowed,egui::Button::new(RichText::new(label).strong()).min_size(egui::vec2(180.,36.))).clicked() {
                        if needs_setup || needs_unlock {result.protection=true;}
                        else if let Err(error)=wizard.begin(){wizard.error=Some(format!("{error:#}"));}
                    }
                    if !allowed { ui.label("Review and accept the iCloud sign-in method above to continue."); }
                    if !wizard.renewal && ui.button("Local or USB drive…").clicked(){result.local=true;}
                    if !wizard.renewal && ui.button("NAS or network storage…").clicked(){result.network=true;}
                    if !wizard.renewal && ui.button("Import existing").clicked(){result.import=true;}
                }
                if ui.add_enabled(!wizard.saving(),egui::Button::new(if phase==Phase::Saved { if wizard.renewal { "Done" } else { "Close without adding" } }else{"Cancel setup"})).clicked(){result.close=true;}
                if let Some(url)=PROVIDERS[wizard.provider].revoke_url(){ui.hyperlink_to("Manage provider access",url);}
            });
            if wizard.saving(){ui.label("Saving connection. Please wait for the result.");}
            else if phase!=Phase::Choose && phase!=Phase::Saved {ui.small("Cancelling discards local setup. Any access already approved in your browser must be revoked with the provider.");}
        });
    result
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn first_connection_action_stays_visible_without_scrolling() {
        for size in [egui::vec2(1100., 940.), egui::vec2(800., 700.)] {
            let ctx = egui::Context::default();
            let mut wizard = Wizard::new("test-connection".into());
            let mut visible = false;
            for _ in 0..5 {
                let output = ctx.run(
                    egui::RawInput {
                        screen_rect: Some(egui::Rect::from_min_size(egui::Pos2::ZERO, size)),
                        ..Default::default()
                    },
                    |ctx| {
                        show(ctx, &mut wizard, true);
                    },
                );
                visible = output.shapes.iter().any(|shape| {
                    if let egui::epaint::Shape::Text(text) = &shape.shape {
                        let bounds = egui::Rect::from_min_size(text.pos, text.galley.size());
                        text.galley.text() == "Set up protection"
                            && shape.clip_rect.contains_rect(bounds)
                            && egui::Rect::from_min_size(egui::Pos2::ZERO, size)
                                .contains_rect(bounds)
                    } else {
                        false
                    }
                });
            }
            assert!(visible, "The setup action must be visible at {size:?}");
        }
    }

    #[test]
    fn provider_choices_render_at_desktop_and_compact_sizes() {
        for size in [egui::vec2(1200., 900.), egui::vec2(800., 700.)] {
            for provider in [0, 1, 2, 3, 4, 5, 6, 7, 8] {
                let ctx = egui::Context::default();
                let mut wizard = Wizard::new("test-connection".into());
                wizard.provider = provider;
                let output = ctx.run(
                    egui::RawInput {
                        screen_rect: Some(egui::Rect::from_min_size(egui::Pos2::ZERO, size)),
                        ..Default::default()
                    },
                    |ctx| {
                        let result = show(ctx, &mut wizard, true);
                        assert!(!result.close && !result.import && !result.add);
                    },
                );
                assert!(!output.shapes.is_empty());
                assert_eq!(wizard.phase(), Phase::Choose);
            }
        }
    }
}
