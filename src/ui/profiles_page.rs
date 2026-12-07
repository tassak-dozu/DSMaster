//! Profiles page: the profile list on the left, the selected profile on the right with the
//! games that switch to it. Games are picked from running apps, recently focused apps, or a
//! file browser.

use std::sync::Arc;
use std::time::Duration;

use gpui::{
    Animation, AnimationExt, ClipboardItem, Context, Div, FontWeight, ImageSource,
    PathPromptOptions, RenderImage, SharedString, Styled, div, ease_out_quint, img, prelude::*, px,
};

use super::icons::{check_icon, close_x_icon, gamepad_icon, plus_icon, trash_icon};
use super::theme::{
    BORDER, BORDER_STRONG, DANGER, DANGER_BORDER, SURFACE, SURFACE_ALT, SURFACE_HOVER, TEXT,
    TEXT_MUTED, TEXT_SECONDARY, WARN, WELL_BG, color,
};
use super::widgets::{subtle_button, text_tooltip, toggle_switch};
use super::{DsMasterView, NOTICE_ERROR_TTL, NOTICE_TTL};
use crate::emu::EmulationMode;
use crate::engine::profiles_store::NamedProfile;
use crate::engine::{RunningApp, exe_icon, known_exe_path, remember_exe_path, running_apps};
use crate::protocol::Transport;

const LIST_W: f32 = 248.0;
const PICKER_MAX_H: f32 = 300.0;
const ICON: f32 = 20.0;

/// Fades an element in while it slides `dy` px into place; replays whenever `id` is new
/// (e.g. per profile, so switching profiles animates).
fn enter<E: Styled + IntoElement + 'static>(
    el: E,
    id: impl Into<SharedString>,
    ms: u64,
    dy: f32,
) -> impl IntoElement {
    el.with_animation(
        gpui::ElementId::Name(id.into()),
        Animation::new(Duration::from_millis(ms)).with_easing(ease_out_quint()),
        move |el, t| el.opacity(t).relative().top(px(dy * (1.0 - t))),
    )
}

/// An app's icon, or a letter tile when it is unknown.
fn icon_tile(icon: Option<Arc<RenderImage>>, exe: &str) -> gpui::AnyElement {
    match icon {
        Some(icon) => img(ImageSource::Render(icon))
            .size(px(ICON))
            .flex_shrink_0()
            .into_any_element(),
        None => div()
            .size(px(ICON))
            .flex_shrink_0()
            .rounded(px(5.0))
            .bg(color(SURFACE_ALT))
            .flex()
            .items_center()
            .justify_center()
            .text_size(px(11.0))
            .font_weight(FontWeight::SEMIBOLD)
            .text_color(color(TEXT_SECONDARY))
            .child(
                exe.chars()
                    .next()
                    .map(|c| c.to_ascii_uppercase().to_string())
                    .unwrap_or_default(),
            )
            .into_any_element(),
    }
}

/// The game picker while it is open: apps with a window when it opened.
pub struct GamePicker {
    running: Vec<RunningApp>,
}

impl DsMasterView {
    /// The icon of an executable DSMaster has seen this session (cached; `None` until then).
    fn app_icon(&self, exe: &str) -> Option<Arc<RenderImage>> {
        if let Some(hit) = self.app_icons.borrow().get(exe) {
            return hit.clone();
        }
        let path = known_exe_path(exe)?;
        let icon = exe_icon(&path).and_then(|(w, h, bgra)| {
            let frame = image::Frame::new(image::RgbaImage::from_raw(w, h, bgra)?);
            Some(Arc::new(RenderImage::new(vec![frame])))
        });
        self.app_icons
            .borrow_mut()
            .insert(exe.to_owned(), icon.clone());
        icon
    }

    /// The profile shown on the right: the picked one, else the active one.
    fn viewed_profile(&self) -> Option<&NamedProfile> {
        let name = self
            .profile_view
            .as_deref()
            .unwrap_or(&self.config.active_profile);
        self.config
            .profiles
            .iter()
            .find(|p| p.name == name)
            .or_else(|| self.config.profiles.first())
    }

    /// Links `exe` to `profile`; an app switches to one profile only, so it leaves any other.
    fn add_game(&mut self, profile: &str, exe: String, cx: &mut Context<Self>) {
        let exe = exe.to_ascii_lowercase();
        let mut moved_from = None;
        for p in &mut self.config.profiles {
            if p.name == profile {
                if !p.has_game(&exe) {
                    p.games.push(exe.clone());
                }
            } else if p.has_game(&exe) {
                p.games.retain(|g| !g.eq_ignore_ascii_case(&exe));
                moved_from = Some(p.name.clone());
            }
        }
        if let Some(from) = moved_from {
            self.set_status_notice(format!("Moved {exe} from '{from}'"), Some(NOTICE_TTL));
        }
        self.game_picker = None;
        self.commit_config(cx);
    }

    fn remove_game(&mut self, profile: &str, exe: &str, cx: &mut Context<Self>) {
        if let Some(p) = self.config.profiles.iter_mut().find(|p| p.name == profile) {
            p.games.retain(|g| !g.eq_ignore_ascii_case(exe));
        }
        self.commit_config(cx);
    }

    /// Opens the system file dialog and links the chosen executable.
    fn browse_for_game(&mut self, profile: String, cx: &mut Context<Self>) {
        let picked = cx.prompt_for_paths(PathPromptOptions {
            files: true,
            directories: false,
            multiple: false,
            prompt: Some("Link game".into()),
        });
        cx.spawn(async move |this, cx| {
            let Ok(Ok(Some(paths))) = picked.await else {
                return;
            };
            let Some(exe) = paths.first().and_then(|p| remember_exe_path(p)) else {
                return;
            };
            let _ = this.update(cx, |view, cx| view.add_game(&profile, exe, cx));
        })
        .detach();
    }

    fn import_profile_from_clipboard(&mut self, cx: &mut Context<Self>) {
        let Some(raw) = cx.read_from_clipboard().and_then(|i| i.text()) else {
            self.set_status_notice("Clipboard has no text to import", Some(NOTICE_TTL));
            cx.notify();
            return;
        };
        let imported = toml::from_str::<NamedProfile>(&raw).ok().or_else(|| {
            toml::from_str::<crate::engine::ControllerProfile>(&raw)
                .ok()
                .map(|settings| NamedProfile {
                    name: "Imported".to_owned(),
                    games: Vec::new(),
                    settings,
                })
        });
        let Some(mut prof) = imported else {
            self.set_status_notice(
                "Clipboard is not valid DSMaster profile TOML",
                Some(NOTICE_ERROR_TTL),
            );
            cx.notify();
            return;
        };
        let base_name = if prof.name.trim().is_empty() {
            "Imported".to_owned()
        } else {
            prof.name.trim().to_owned()
        };
        let name = self.unique_profile_name(&base_name);
        prof.name = name.clone();
        // Imported games would silently steal apps from existing profiles.
        prof.games.clear();
        self.config.profiles.push(prof);
        self.set_controller_profile(self.edit_mac(), Some(name.clone()));
        self.profile_view = None;
        self.commit_config(cx);
        self.set_status_notice(format!("Imported profile '{name}'"), Some(NOTICE_TTL));
        cx.notify();
    }

    fn unique_profile_name(&self, base: &str) -> String {
        let mut name = base.to_owned();
        let mut n = 2usize;
        while self.config.profiles.iter().any(|p| p.name == name) {
            name = format!("{base} ({n})");
            n += 1;
        }
        name
    }

    fn duplicate_profile(&mut self, name: &str, cx: &mut Context<Self>) {
        let Some(src) = self
            .config
            .profiles
            .iter()
            .find(|p| p.name == name)
            .cloned()
        else {
            return;
        };
        let copy = self.unique_profile_name(&src.name);
        self.config.profiles.push(NamedProfile {
            name: copy.clone(),
            games: Vec::new(),
            settings: src.settings,
        });
        self.profile_view = Some(copy);
        self.commit_config(cx);
    }

    fn copy_profile_toml(&mut self, name: &str, cx: &mut Context<Self>) {
        let Some(p) = self.config.profiles.iter().find(|p| p.name == name) else {
            return;
        };
        match toml::to_string_pretty(p) {
            Ok(text) => {
                cx.write_to_clipboard(ClipboardItem::new_string(text));
                self.set_status_notice(
                    format!("Copied '{name}' to the clipboard"),
                    Some(NOTICE_TTL),
                );
            }
            Err(e) => self.set_status_notice(format!("Export failed: {e}"), Some(NOTICE_ERROR_TTL)),
        }
        cx.notify();
    }

    fn reset_profile(&mut self, name: &str, cx: &mut Context<Self>) {
        if let Some(p) = self.config.profiles.iter_mut().find(|p| p.name == name) {
            p.settings = crate::engine::ControllerProfile::default();
        }
        self.sync_picker_hsv();
        self.commit_config(cx);
    }

    pub(super) fn render_profiles_page(&self, cx: &mut Context<Self>) -> Div {
        div()
            .flex()
            .flex_col()
            .gap_4()
            .child(self.render_profiles_header(cx))
            .child(
                div()
                    .flex()
                    .items_start()
                    .gap_4()
                    .child(self.render_profile_list(cx))
                    .child(self.render_profile_detail(cx)),
            )
    }

    fn render_profiles_header(&self, cx: &mut Context<Self>) -> Div {
        div()
            .flex()
            .flex_wrap()
            .items_center()
            .justify_between()
            .gap_3()
            .child(
                div()
                    .flex()
                    .flex_col()
                    .gap_1()
                    .child(
                        div()
                            .text_size(px(22.0))
                            .font_weight(FontWeight::MEDIUM)
                            .child("Profiles"),
                    )
                    .child(div().text_sm().text_color(color(TEXT_MUTED)).child(
                        "Settings for each game, switched automatically when the game is focused",
                    )),
            )
            .child(
                div()
                    .flex()
                    .items_center()
                    .gap_2()
                    .child(
                        div()
                            .h(px(36.0))
                            .flex()
                            .items_center()
                            .gap_3()
                            .px_3()
                            .rounded(px(8.0))
                            .bg(color(SURFACE))
                            .border_1()
                            .border_color(color(BORDER))
                            .child(
                                div()
                                    .text_size(px(13.0))
                                    .font_weight(FontWeight::MEDIUM)
                                    .text_color(color(TEXT_SECONDARY))
                                    .whitespace_nowrap()
                                    .child("Auto-switch"),
                            )
                            .child(
                                toggle_switch("prof-auto-sw", self.config.auto_switch_profiles)
                                    .on_click(cx.listener(|this, _, _, cx| {
                                        this.config.auto_switch_profiles =
                                            !this.config.auto_switch_profiles;
                                        this.commit_config(cx);
                                    })),
                            ),
                    )
                    .child(
                        subtle_button("prof-import-btn", "Import")
                            .h(px(36.0))
                            .tooltip(text_tooltip("Import a profile copied as TOML"))
                            .on_click(cx.listener(|this, _, _, cx| {
                                this.import_profile_from_clipboard(cx);
                            })),
                    )
                    .child(
                        // The page's one primary action: a raised graphite step above its neighbours.
                        div()
                            .id("prof-create-btn")
                            .h(px(36.0))
                            .px_3p5()
                            .flex()
                            .items_center()
                            .gap_1p5()
                            .flex_shrink_0()
                            .rounded(px(8.0))
                            .bg(color(0x3A3E47))
                            .border_1()
                            .border_color(color(0x4A505C))
                            .text_size(px(13.0))
                            .font_weight(FontWeight::MEDIUM)
                            .text_color(color(TEXT))
                            .cursor_pointer()
                            .hover(|s| s.bg(color(0x444955)).border_color(color(0x565D6A)))
                            .child(plus_icon(12.0, TEXT))
                            .child("New profile")
                            .on_click(cx.listener(|this, _, _, cx| {
                                this.create_profile(cx);
                                this.profile_view = None;
                            })),
                    ),
            )
    }

    fn render_profile_list(&self, cx: &mut Context<Self>) -> Div {
        let viewed = self.viewed_profile().map(|p| p.name.clone());
        let mut list = div()
            .w(px(LIST_W))
            .flex_shrink_0()
            .flex()
            .flex_col()
            .gap_0p5()
            .p_1p5()
            .rounded(px(12.0))
            .bg(color(SURFACE))
            .border_1()
            .border_color(color(BORDER));
        for (idx, p) in self.config.profiles.iter().enumerate() {
            let selected = viewed.as_deref() == Some(p.name.as_str());
            let active = p.name == self.config.active_profile;
            let games = match p.games.len() {
                0 => "No games".to_owned(),
                1 => p.games[0].clone(),
                n => format!("{n} games"),
            };
            let pick = p.name.clone();
            let row_key = format!("prof-row-in-{}", p.name);
            list = list.child(enter(
                div()
                    .id(("prof-row", idx))
                    .px_3()
                    .py_2()
                    .rounded(px(8.0))
                    .flex()
                    .items_center()
                    .justify_between()
                    .gap_2()
                    .cursor_pointer()
                    .when(selected, |d| d.bg(color(SURFACE_ALT)))
                    .when(!selected, |d| d.hover(|s| s.bg(color(WELL_BG))))
                    .on_click(cx.listener(move |this, _, _, cx| {
                        this.profile_view = Some(pick.clone());
                        this.confirm_delete = None;
                        this.game_picker = None;
                        cx.notify();
                    }))
                    .child(
                        div()
                            .min_w(px(0.0))
                            .flex()
                            .flex_col()
                            .child(
                                div()
                                    .text_size(px(14.0))
                                    .font_weight(FontWeight::MEDIUM)
                                    .text_color(color(if selected { TEXT } else { TEXT_SECONDARY }))
                                    .whitespace_nowrap()
                                    .overflow_hidden()
                                    .text_ellipsis()
                                    .child(p.name.clone()),
                            )
                            .child(
                                div()
                                    .text_size(px(12.0))
                                    .text_color(color(TEXT_MUTED))
                                    .whitespace_nowrap()
                                    .overflow_hidden()
                                    .text_ellipsis()
                                    .child(games),
                            ),
                    )
                    .when(active, |d| {
                        d.child(
                            div()
                                .flex_shrink_0()
                                .text_size(px(12.0))
                                .text_color(color(TEXT_MUTED))
                                .child("Active"),
                        )
                    }),
                row_key,
                160,
                0.0,
            ));
        }
        list
    }

    fn render_profile_detail(&self, cx: &mut Context<Self>) -> Div {
        let card = div()
            .flex_1()
            .min_w(px(0.0))
            .p_5()
            .rounded(px(12.0))
            .bg(color(SURFACE))
            .border_1()
            .border_color(color(BORDER))
            .flex()
            .flex_col()
            .gap_5();
        let Some(p) = self.viewed_profile() else {
            return card;
        };
        let name = p.name.clone();
        let active = name == self.config.active_profile;

        let emu = match p.settings.emulation {
            EmulationMode::Xbox360 => "Xbox 360",
            EmulationMode::DualShock4 => "DualShock 4",
            EmulationMode::DualSense => "DualSense",
            EmulationMode::None => "Passthrough",
        };
        let remapped = match p.settings.button_map.custom_count() {
            0 => "Default buttons".to_owned(),
            n => format!("{n} buttons remapped"),
        };
        let summary = format!(
            "{emu} · {} curve · {remapped}",
            p.settings.left_stick.curve.label()
        );

        let activate = name.clone();
        let title =
            div()
                .flex()
                .items_start()
                .justify_between()
                .gap_3()
                .child(
                    div()
                        .min_w(px(0.0))
                        .flex()
                        .flex_col()
                        .gap_1()
                        .child(
                            div()
                                .text_size(px(18.0))
                                .font_weight(FontWeight::SEMIBOLD)
                                .child(name.clone()),
                        )
                        .child(
                            div()
                                .text_size(px(13.0))
                                .text_color(color(TEXT_MUTED))
                                .child(summary),
                        ),
                )
                .child(if active {
                    div()
                        .flex_shrink_0()
                        .h(px(32.0))
                        .flex()
                        .items_center()
                        .child(
                            div()
                                .h(px(24.0))
                                .px_2()
                                .flex()
                                .items_center()
                                .rounded(px(6.0))
                                .bg(color(WELL_BG))
                                .border_1()
                                .border_color(color(BORDER))
                                .text_size(px(12.0))
                                .text_color(color(TEXT_SECONDARY))
                                .child("Active"),
                        )
                } else {
                    div().flex_shrink_0().child(
                        subtle_button("prof-activate", "Activate").on_click(cx.listener(
                            move |this, _, _, cx| {
                                this.config.active_profile = activate.clone();
                                this.sync_picker_hsv();
                                this.commit_config(cx);
                            },
                        )),
                    )
                });

        div().flex_1().min_w(px(0.0)).child(enter(
            card.child(title)
                .children(self.render_controllers(&name, cx))
                .child(self.render_games(p, cx))
                .child(self.render_profile_actions(&name, cx)),
            format!("prof-detail-{name}"),
            220,
            8.0,
        ))
    }

    /// Which connected controllers use this profile. Shown once there is a choice to make:
    /// two or more controllers, or one that is pinned.
    fn render_controllers(&self, profile: &str, cx: &mut Context<Self>) -> Option<Div> {
        let pads: Vec<(usize, [u8; 6], Transport)> = self
            .snapshots
            .iter()
            .enumerate()
            .filter(|(_, s)| s.active)
            .map(|(i, s)| (i, s.mac_address, s.transport))
            .collect();
        let any_pinned = pads
            .iter()
            .any(|(_, mac, _)| self.config.pinned_profile(*mac).is_some());
        if pads.len() < 2 && !any_pinned {
            return None;
        }
        let mut list = div().flex().flex_col().gap_1p5();
        for (i, mac, transport) in pads {
            let pinned = self.config.pinned_profile(mac) == Some(profile);
            let uses = self.config.profile_name_for(mac) == profile;
            let pick = profile.to_owned();
            let state = if pinned {
                div()
                    .flex()
                    .items_center()
                    .gap_1()
                    .child(
                        div()
                            .flex()
                            .items_center()
                            .gap_1()
                            .pr_1()
                            .text_size(px(13.0))
                            .text_color(color(TEXT))
                            .child("Pinned"),
                    )
                    .child(
                        div()
                            .id(("prof-pad-unpin", i))
                            .size(px(30.0))
                            .flex()
                            .items_center()
                            .justify_center()
                            .rounded(px(6.0))
                            .cursor_pointer()
                            .hover(|s| s.bg(color(SURFACE_HOVER)))
                            .tooltip(text_tooltip("Unpin: follow the active profile"))
                            .on_click(cx.listener(move |this, _, _, cx| {
                                this.set_controller_profile(mac, None);
                                this.commit_config(cx);
                            }))
                            .child(close_x_icon(12.0, TEXT_MUTED)),
                    )
            } else if uses {
                div()
                    .pr_2()
                    .text_size(px(13.0))
                    .text_color(color(TEXT_MUTED))
                    .child("Following active")
            } else {
                div().child(
                    div()
                        .id(("prof-pad-use", i))
                        .h(px(28.0))
                        .px_2()
                        .flex()
                        .items_center()
                        .rounded(px(6.0))
                        .text_size(px(13.0))
                        .text_color(color(TEXT))
                        .cursor_pointer()
                        .hover(|s| s.bg(color(SURFACE_HOVER)).text_color(color(TEXT)))
                        .on_click(cx.listener(move |this, _, _, cx| {
                            this.set_controller_profile(mac, Some(pick.clone()));
                            this.commit_config(cx);
                        }))
                        .child("Use here"),
                )
            };
            list = list.child(
                div()
                    .h(px(40.0))
                    .pl_3()
                    .pr_1()
                    .flex()
                    .items_center()
                    .justify_between()
                    .rounded(px(8.0))
                    .bg(color(WELL_BG))
                    .border_1()
                    .border_color(color(BORDER))
                    .child(
                        div()
                            .flex()
                            .items_center()
                            .gap_2p5()
                            .child(gamepad_icon(15.0, TEXT_SECONDARY))
                            .child(div().text_size(px(13.0)).child(format!("Pad {}", i + 1)))
                            .child(
                                div()
                                    .text_size(px(12.0))
                                    .text_color(color(TEXT_MUTED))
                                    .child(match transport {
                                        Transport::Usb => "USB",
                                        Transport::Bluetooth => "Bluetooth",
                                    }),
                            ),
                    )
                    .child(state),
            );
        }
        Some(
            div()
                .flex()
                .flex_col()
                .gap_3()
                .child(
                    div()
                        .flex()
                        .flex_col()
                        .gap_0p5()
                        .child(
                            div()
                                .text_size(px(14.0))
                                .font_weight(FontWeight::MEDIUM)
                                .child("Controllers"),
                        )
                        .child(
                            div()
                                .text_size(px(13.0))
                                .text_color(color(TEXT_MUTED))
                                .child("A pinned controller keeps this profile when games switch the others."),
                        ),
                )
                .child(list),
        )
    }

    fn render_games(&self, p: &NamedProfile, cx: &mut Context<Self>) -> Div {
        let open = self.game_picker.is_some();
        let toggle_picker = div()
            .id("prof-add-game")
            .flex_shrink_0()
            .h(px(28.0))
            .px_2()
            .flex()
            .items_center()
            .gap_1p5()
            .rounded(px(6.0))
            .text_size(px(13.0))
            .text_color(color(TEXT))
            .cursor_pointer()
            .hover(|s| s.bg(color(SURFACE_HOVER)).text_color(color(TEXT)))
            .on_click(cx.listener(|this, _, _, cx| {
                this.game_picker = match this.game_picker {
                    Some(_) => None,
                    None => Some(GamePicker {
                        running: running_apps(),
                    }),
                };
                cx.notify();
            }))
            .when(!open, |d| d.child(plus_icon(11.0, TEXT_SECONDARY)))
            .child(if open { "Done" } else { "Add game" });
        let mut section = div().flex().flex_col().gap_3().child(
            div()
                .flex()
                .items_start()
                .justify_between()
                .gap_3()
                .child(
                    div()
                        .flex()
                        .flex_col()
                        .gap_0p5()
                        .child(
                            div()
                                .text_size(px(14.0))
                                .font_weight(FontWeight::MEDIUM)
                                .child("Games"),
                        )
                        .child(
                            div()
                                .text_size(px(13.0))
                                .text_color(color(if self.config.auto_switch_profiles {
                                    TEXT_MUTED
                                } else {
                                    WARN
                                }))
                                .child(if self.config.auto_switch_profiles {
                                    "This profile turns on when one of these is focused."
                                } else {
                                    "Auto-switch is off, so these games won't switch profiles."
                                }),
                        ),
                )
                .child(toggle_picker),
        );

        let mut list = div().flex().flex_col().gap_1p5();
        if p.games.is_empty() {
            list = list.child(
                div()
                    .text_size(px(13.0))
                    .text_color(color(TEXT_MUTED))
                    .child("No games linked yet."),
            );
        }
        for (i, exe) in p.games.iter().enumerate() {
            let (profile, game) = (p.name.clone(), exe.clone());
            list = list.child(enter(
                div()
                    .h(px(40.0))
                    .pl_3()
                    .pr_1()
                    .flex()
                    .items_center()
                    .justify_between()
                    .rounded(px(8.0))
                    .bg(color(WELL_BG))
                    .border_1()
                    .border_color(color(BORDER))
                    .child(
                        div()
                            .flex()
                            .items_center()
                            .gap_2p5()
                            .child(icon_tile(self.app_icon(exe), exe))
                            .child(div().text_size(px(13.0)).child(exe.clone())),
                    )
                    .child(
                        div()
                            .id(("prof-game-rm", i))
                            .size(px(30.0))
                            .flex()
                            .items_center()
                            .justify_center()
                            .rounded(px(6.0))
                            .cursor_pointer()
                            .hover(|s| s.bg(color(SURFACE_HOVER)))
                            .tooltip(text_tooltip("Remove"))
                            .on_click(cx.listener(move |this, _, _, cx| {
                                this.remove_game(&profile, &game, cx);
                            }))
                            .child(close_x_icon(12.0, TEXT_MUTED)),
                    ),
                format!("prof-game-in-{}-{exe}", p.name),
                180,
                4.0,
            ));
        }
        section = section.child(list);

        if let Some(picker) = &self.game_picker {
            section = section.child(self.render_game_picker(p, picker, cx));
        }
        section
    }

    fn render_game_picker(
        &self,
        p: &NamedProfile,
        picker: &GamePicker,
        cx: &mut Context<Self>,
    ) -> impl IntoElement {
        let recent: Vec<String> = self
            .engine
            .as_ref()
            .map(|e| e.recent_foreground_exes())
            .unwrap_or_default()
            .into_iter()
            .filter(|exe| !picker.running.iter().any(|a| &a.exe == exe))
            .collect();
        let nothing_to_offer = picker.running.is_empty() && recent.is_empty();

        let heading = |text: &'static str| {
            div()
                .px_2()
                .pt_2()
                .pb_1()
                .text_size(px(11.0))
                .font_weight(FontWeight::MEDIUM)
                .text_color(color(TEXT_MUTED))
                .child(text)
        };
        let mut list = div()
            .id("prof-picker")
            .max_h(px(PICKER_MAX_H))
            .overflow_y_scroll()
            .flex()
            .flex_col();
        let item = |key: String, title: String, exe: Option<String>| {
            let linked = p.has_game(exe.as_deref().unwrap_or(&title));
            let pick = exe.clone().unwrap_or_else(|| title.clone());
            let icon = icon_tile(self.app_icon(&pick), &pick);
            let profile = p.name.clone();
            div()
                .id(SharedString::from(key))
                .flex_shrink_0()
                .h(px(38.0))
                .px_2()
                .flex()
                .items_center()
                .justify_between()
                .gap_3()
                .rounded(px(6.0))
                .when(!linked, |d| {
                    d.cursor_pointer()
                        .hover(|s| s.bg(color(SURFACE_HOVER)))
                        .on_click(cx.listener(move |this, _, _, cx| {
                            this.add_game(&profile, pick.clone(), cx);
                        }))
                })
                .child(
                    div()
                        .min_w(px(0.0))
                        .flex()
                        .items_center()
                        .gap_2p5()
                        .child(icon)
                        .child(
                            div()
                                .text_size(px(13.0))
                                .text_color(color(if linked { TEXT_MUTED } else { TEXT }))
                                .whitespace_nowrap()
                                .overflow_hidden()
                                .text_ellipsis()
                                .child(title),
                        )
                        .children(exe.map(|e| {
                            div()
                                .flex_shrink_0()
                                .text_size(px(12.0))
                                .text_color(color(TEXT_MUTED))
                                .child(e)
                        })),
                )
                .when(linked, |d| d.child(check_icon(14.0, TEXT_MUTED)))
        };
        if !picker.running.is_empty() {
            list = list.child(heading("RUNNING NOW"));
            for (i, app) in picker.running.iter().enumerate() {
                list = list.child(item(
                    format!("prof-run-{i}"),
                    app.title.clone(),
                    Some(app.exe.clone()),
                ));
            }
        }
        if !recent.is_empty() {
            list = list.child(heading("RECENTLY USED"));
            for (i, exe) in recent.into_iter().enumerate() {
                list = list.child(item(format!("prof-recent-{i}"), exe, None));
            }
        }
        if nothing_to_offer {
            list = list.child(
                div()
                    .px_2()
                    .py_2()
                    .text_size(px(13.0))
                    .text_color(color(TEXT_MUTED))
                    .child("Open the game once and it will show up here."),
            );
        }

        let profile = p.name.clone();
        let panel = div()
            .p_1()
            .rounded(px(10.0))
            .bg(color(WELL_BG))
            .border_1()
            .border_color(color(BORDER_STRONG))
            .flex()
            .flex_col()
            .child(list)
            .child(div().h(px(1.0)).my_1().bg(color(BORDER)))
            .child(
                div()
                    .id("prof-browse")
                    .h(px(38.0))
                    .px_2()
                    .flex()
                    .items_center()
                    .gap_2()
                    .rounded(px(6.0))
                    .text_size(px(13.0))
                    .text_color(color(TEXT_SECONDARY))
                    .cursor_pointer()
                    .hover(|s| s.bg(color(SURFACE_HOVER)).text_color(color(TEXT)))
                    .on_click(cx.listener(move |this, _, _, cx| {
                        this.browse_for_game(profile.clone(), cx);
                    }))
                    .child(plus_icon(12.0, TEXT_MUTED))
                    .child("Browse for a game's .exe…"),
            );
        enter(panel, "prof-picker-in", 200, -6.0)
    }

    fn render_profile_actions(&self, name: &str, cx: &mut Context<Self>) -> Div {
        let ask = name.to_owned();
        let (dup, copy, reset, del) = (
            name.to_owned(),
            name.to_owned(),
            name.to_owned(),
            name.to_owned(),
        );
        let mut row = div()
            .pt_4()
            .border_t_1()
            .border_color(color(BORDER))
            .flex()
            .items_center()
            .gap_2()
            .child(subtle_button("prof-dup", "Duplicate").on_click(cx.listener(
                move |this, _, _, cx| {
                    this.duplicate_profile(&dup, cx);
                },
            )))
            .child(
                subtle_button("prof-copy", "Copy as TOML").on_click(cx.listener(
                    move |this, _, _, cx| {
                        this.copy_profile_toml(&copy, cx);
                    },
                )),
            )
            .child(
                subtle_button("prof-reset", "Reset settings")
                    .tooltip(text_tooltip("Reset this profile's settings to defaults"))
                    .on_click(cx.listener(move |this, _, _, cx| {
                        this.reset_profile(&reset, cx);
                    })),
            );
        if self.config.profiles.len() <= 1 {
            return row;
        }
        row = row.child(div().flex_1());
        if self.confirm_delete.as_deref() == Some(name) {
            // Second step: say what goes, then a solid red Delete next to Cancel.
            return row.child(enter(
                div()
                    .flex()
                    .items_center()
                    .gap_2()
                    .child(
                        div()
                            .pr_1()
                            .text_size(px(13.0))
                            .text_color(color(TEXT_SECONDARY))
                            .child(format!("Delete “{name}”? This can't be undone.")),
                    )
                    .child(
                        subtle_button("prof-del-cancel", "Cancel").on_click(cx.listener(
                            |this, _, _, cx| {
                                this.confirm_delete = None;
                                cx.notify();
                            },
                        )),
                    )
                    .child(
                        div()
                            .id("prof-del-confirm")
                            .h(px(32.0))
                            .px_3()
                            .flex()
                            .items_center()
                            .gap_1p5()
                            .flex_shrink_0()
                            .rounded(px(8.0))
                            .bg(color(0x8E2F35))
                            .border_1()
                            .border_color(color(0xA8393F))
                            .text_size(px(13.0))
                            .font_weight(FontWeight::MEDIUM)
                            .text_color(color(TEXT))
                            .cursor_pointer()
                            .hover(|s| s.bg(color(0xA0353C)))
                            .on_click(cx.listener(move |this, _, _, cx| {
                                this.confirm_delete = None;
                                this.delete_profile(&del, cx);
                                this.profile_view = None;
                                this.game_picker = None;
                            }))
                            .child(trash_icon(13.0, TEXT))
                            .child("Delete"),
                    ),
                format!("prof-del-ask-{name}"),
                160,
                0.0,
            ));
        }
        row.child(
            div()
                .id("prof-del")
                .h(px(32.0))
                .px_3()
                .flex()
                .items_center()
                .gap_1p5()
                .flex_shrink_0()
                .rounded(px(8.0))
                .bg(color(SURFACE_ALT))
                .border_1()
                .border_color(color(DANGER_BORDER))
                .text_size(px(13.0))
                .text_color(color(DANGER))
                .cursor_pointer()
                .hover(|s| s.bg(color(0x3A2427)).border_color(color(0x6A3A3F)))
                .on_click(cx.listener(move |this, _, _, cx| {
                    this.confirm_delete = Some(ask.clone());
                    cx.notify();
                }))
                .child(trash_icon(13.0, DANGER))
                .child("Delete"),
        )
    }
}
