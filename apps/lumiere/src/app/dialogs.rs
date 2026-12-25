//! Dialogs and transient feedback cards.

use super::*;

impl App {
    // -- dialogs -----------------------------------------------------------

    pub(super) fn options_window(&mut self, ctx: &Context) {
        let lang = self.lang;
        let mut clear_cache = false;
        let mut rescan = false;
        let mut open = self.settings_open;
        // The OS is the source of truth for the file type bindings, so the
        // checkboxes are (re)read from it every time the window opens; the
        // map is dropped again on close so the next open starts fresh.
        if self.file_type_bindings.is_none() {
            let bound = filetypes::bound_groups();
            self.file_type_bindings = Some(
                filetypes::groups()
                    .iter()
                    .filter(|group| group.available())
                    .map(|group| (group.id, bound.contains(group.id)))
                    .collect(),
            );
        }
        let mut pending: Vec<(&'static str, bool)> = Vec::new();
        egui::Window::new(super::i18n::tr(lang, "Settings").as_ref())
            .open(&mut open)
            .collapsible(false)
            .resizable(false)
            .default_width(410.0)
            .default_pos([320.0, 200.0])
            .show(ctx, |ui| {
                ui.set_width(390.0);
                ui.add_space(2.0);

                Self::settings_group(ui, &super::i18n::tr(lang, "Browser"), None, |ui| {
                    ui.horizontal(|ui| {
                        ui.label(super::i18n::tr(lang, "Thumbnail size").as_ref());
                        ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                            ui.label(format!("{} px", self.thumb_size));
                            let mut size = self.thumb_size as f32;
                            if theme::settings_slider(ui, &mut size, 32.0..=320.0, 1.0).changed() {
                                self.thumb_size = size.round() as u32;
                                self.caches.clear_thumbs();
                            }
                        });
                    });
                    ui.separator();
                    ui.horizontal(|ui| {
                        ui.label(super::i18n::tr(lang, "Show folders in browser").as_ref());
                        ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                            if theme::settings_switch(ui, &mut self.show_folders).changed() {
                                rescan = true;
                            }
                        });
                    });
                });

                Self::settings_group(ui, &super::i18n::tr(lang, "Viewer"), None, |ui| {
                    ui.horizontal(|ui| {
                        ui.label(super::i18n::tr(lang, "Use black background").as_ref());
                        ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                            if theme::settings_switch(ui, &mut self.canvas_dark).changed() {
                                ctx.request_repaint();
                            }
                        });
                    });
                });

                Self::settings_group(ui, &super::i18n::tr(lang, "Slideshow"), None, |ui| {
                    ui.horizontal(|ui| {
                        ui.label(super::i18n::tr(lang, "Change image every").as_ref());
                        ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                            ui.label(format!("{:.1} s", self.slideshow_delay));
                            theme::settings_slider(ui, &mut self.slideshow_delay, 0.5..=30.0, 0.5);
                        });
                    });
                    ui.separator();
                    ui.horizontal(|ui| {
                        ui.label(super::i18n::tr(lang, "Enter full screen automatically").as_ref());
                        ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                            theme::settings_switch(ui, &mut self.slideshow_fullscreen);
                        });
                    });
                });

                Self::settings_group(ui, &super::i18n::tr(lang, "Storage"), None, |ui| {
                    ui.horizontal(|ui| {
                        ui.label(super::i18n::tr(lang, "Thumbnail cache").as_ref());
                        ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                            if ui.button(super::i18n::tr(lang, "Clear Cache…").as_ref()).clicked() {
                                clear_cache = true;
                            }
                        });
                    });
                    ui.add_space(2.0);
                    ui.label(
                        egui::RichText::new(imaging::cache_root().display().to_string())
                            .small()
                            .color(ui.visuals().weak_text_color()),
                    );
                });

                // 12–15 rows depending on platform — more than a short
                // display fits; cap the visible rows so the card scrolls
                // instead of pushing the window off screen.
                let row_height =
                    ui.spacing().interact_size.y + 2.0 * ui.spacing().item_spacing.y + 1.0;
                Self::settings_group(ui, &super::i18n::tr(lang, "File Types"), Some(6.0 * row_height), |ui| {
                    let bindings = self
                        .file_type_bindings
                        .as_mut()
                        .expect("loaded before the window was shown");
                    // Rows the OS can actually bind on this platform; the
                    // rest of the table (e.g. RAW on macOS, where the types
                    // have no system UTI) is hidden rather than dead.
                    let available: Vec<_> = filetypes::groups()
                        .iter()
                        .filter(|group| group.available())
                        .collect();
                    for (index, group) in available.iter().enumerate() {
                        let on = bindings
                            .get_mut(group.id)
                            .expect("every available group has a checkbox");
                        ui.horizontal(|ui| {
                            ui.label(group.label);
                            ui.with_layout(
                                egui::Layout::right_to_left(egui::Align::Center),
                                |ui| {
                                    let response = theme::settings_switch(ui, on);
                                    theme::note_rect(ui, group.label, response.rect);
                                    if response.changed() {
                                        pending.push((group.id, *on));
                                    }
                                },
                            );
                        });
                        if index + 1 < available.len() {
                            ui.separator();
                        }
                    }
                });
            });
        self.settings_open = open;

        // On macOS the change sits pending until the user confirms it in the
        // system prompt; say so, or the toggle looks like it did nothing
        // until the old app keeps opening the files.
        #[cfg(all(target_os = "macos", not(test)))]
        let prompt_expected = !pending.is_empty();

        // Apply the toggles to the OS; on failure roll the checkbox back so
        // the UI never disagrees with the system state.
        for (id, on) in pending {
            if let Err(message) = filetypes::set_binding(id, on) {
                if let Some(slot) = self
                    .file_type_bindings
                    .as_mut()
                    .and_then(|map| map.get_mut(id))
                {
                    *slot = !on;
                }
                self.notify(self.fmt("File types: {message}", &[("message", &message)]));
            }
        }
        #[cfg(all(target_os = "macos", not(test)))]
        if prompt_expected {
            self.notify(self.t("macOS will ask you to confirm the new default app").into_owned());
        }
        if !open {
            self.file_type_bindings = None;
        }

        if clear_cache {
            let removed = imaging::clear_thumbnail_cache().unwrap_or(0);
            self.caches.clear_thumbs();
            let (_, dropped) = self.loader.bump_generation();
            self.caches.abandon(&dropped);
            self.notify(self.fmt("Cleared {n} cached thumbnail(s)", &[("n", &removed.to_string())]));
        }
        if rescan {
            self.rescan();
        }
    }

    /// An inset preference group: a compact approximation of the grouped
    /// rows used by macOS Settings, with controls aligned in a quiet card.
    /// With a `max_height`, long groups scroll inside the card instead of
    /// growing the window off small displays.
    pub(super) fn settings_group(
        ui: &mut egui::Ui,
        title: &str,
        max_height: Option<f32>,
        add_contents: impl FnOnce(&mut egui::Ui),
    ) {
        ui.label(
            egui::RichText::new(title)
                .small()
                .color(ui.visuals().weak_text_color()),
        );
        ui.add_space(2.0);
        egui::Frame::new()
            .fill(ui.visuals().widgets.inactive.weak_bg_fill)
            .corner_radius(8.0)
            .inner_margin(egui::Margin::symmetric(12, 9))
            .show(ui, |ui| {
                if let Some(max_height) = max_height {
                    egui::ScrollArea::vertical()
                        .max_height(max_height)
                        .show(ui, add_contents);
                } else {
                    ui.scope(add_contents);
                }
            });
        ui.add_space(8.0);
    }

    pub(super) fn about_window(&mut self, ctx: &Context) {
        let lang = self.lang;
        let mut open = self.about_open;
        let icon = self.about_icon(ctx);
        egui::Window::new(super::i18n::tr(lang, "About Lumiere").as_ref())
            .open(&mut open)
            .resizable(false)
            .default_pos([360.0, 220.0])
            .show(ctx, |ui| {
                // The window's default 8px margin is a touch cramped at this
                // size; pad each side by another 8 so the text has room.
                ui.horizontal(|ui| {
                    ui.add_space(8.0);
                    ui.horizontal(|ui| {
                        let (rect, _) =
                            ui.allocate_exact_size(egui::vec2(80.0, 80.0), egui::Sense::hover());
                        match icon.as_ref() {
                            Some(icon) => {
                                ui.painter().image(
                                    icon.id(),
                                    rect,
                                    egui::Rect::from_min_max(
                                        egui::pos2(0.0, 0.0),
                                        egui::pos2(1.0, 1.0),
                                    ),
                                    egui::Color32::WHITE,
                                );
                            }
                            // 圖示解碼失敗時仍保留可辨識的替代圖示。
                            None => {
                                theme::draw_icon(
                                    ui,
                                    rect.center(),
                                    72.0,
                                    Icon::Image,
                                    ui.visuals().text_color(),
                                );
                            }
                        }
                        ui.vertical(|ui| {
                            ui.label(egui::RichText::new("Lumiere").strong());
                            ui.label(self.fmt("Version {version}", &[("version", env!("CARGO_PKG_VERSION"))]));
                        });
                    });
                    ui.add_space(8.0);
                });
            });
        self.about_open = open;
    }

    /// 使用與主視窗相同的內嵌圖示，不依賴執行目錄或外部檔案。
    pub(super) fn about_icon(&mut self, ctx: &Context) -> Option<TextureHandle> {
        if self.app_icon.is_none() {
            if let Ok(decoded) = image::load_from_memory(include_bytes!(
                "../../../../assets/AppIcon.png"
            ))
            .map(|img| {
                // 先縮小至顯示大小的兩倍，避免 egui 線性取樣時模糊。
                img.resize(160, 160, image::imageops::FilterType::Lanczos3)
                    .to_rgba8()
            }) {
                let (width, height) = decoded.dimensions();
                let img = egui::ColorImage::from_rgba_unmultiplied(
                    [width as usize, height as usize],
                    decoded.as_ref(),
                );
                self.app_icon = Some(ctx.load_texture("app-icon", img, Default::default()));
            }
        }
        self.app_icon.clone()
    }

    pub(super) fn explore_window(&mut self, ctx: &Context) {
        let lang = self.lang;
        let mut open = self.explore_open;
        let mut choose: Option<PathBuf> = None;
        let mut browse: Option<PathBuf> = None;
        let current = self.explore_path.clone();
        egui::Window::new(super::i18n::tr(lang, "Explore Folder").as_ref())
            .open(&mut open)
            .default_pos([340.0, 180.0])
            .default_size([420.0, 380.0])
            .show(ctx, |ui| {
                ui.horizontal(|ui| {
                    if ui.button(super::i18n::tr(lang, "Up").as_ref()).clicked() {
                        if let Some(parent) = current.parent() {
                            browse = Some(parent.to_path_buf());
                        }
                    }
                    ui.label(egui::RichText::new(current.display().to_string()).monospace());
                });
                ui.separator();
                egui::ScrollArea::vertical()
                    .auto_shrink([false, false])
                    .show(ui, |ui| {
                        let dirs = fsmodel::read_directory(&current, true, "*.*");
                        for entry in dirs.iter().filter(|e| e.is_dir) {
                            let response = ui.selectable_label(false, &entry.name);
                            if response.double_clicked() || response.clicked() {
                                browse = Some(entry.path.clone());
                            }
                        }
                        if dirs.iter().all(|e| !e.is_dir) {
                            ui.label(super::i18n::tr(lang, "(no folders)").as_ref());
                        }
                    });
                ui.separator();
                if ui.button(super::i18n::tr(lang, "Select this folder").as_ref()).clicked() {
                    choose = Some(current.clone());
                }
            });
        self.explore_open = open;
        if let Some(path) = browse {
            self.explore_path = path;
        }
        if let Some(path) = choose {
            self.set_dir(path);
        }
    }

    pub(super) fn rename_window(&mut self, ctx: &Context) {
        let lang = self.lang;
        let Some(path) = self.rename_target.clone() else {
            return;
        };
        let mut commit = false;
        let mut cancel = false;
        egui::Window::new(super::i18n::tr(lang, "Rename").as_ref())
            .collapsible(false)
            .resizable(false)
            .anchor(egui::Align2::CENTER_CENTER, [0.0, 0.0])
            .show(ctx, |ui| {
                if let Some(parent) = path.parent() {
                    ui.label(parent.display().to_string());
                }
                let response = ui.add(
                    egui::TextEdit::singleline(&mut self.rename_text)
                        .desired_width(320.0)
                        .cursor_at_end(true),
                );
                self.text_field_ids.push(response.id);
                response.request_focus();
                ui.add_space(8.0);
                ui.horizontal(|ui| {
                    if ui.button(super::i18n::tr(lang, "Rename").as_ref()).clicked() {
                        commit = true;
                    }
                    if ui.button(super::i18n::tr(lang, "Cancel").as_ref()).clicked() {
                        cancel = true;
                    }
                });
                if response.lost_focus() && ui.input(|i| i.key_pressed(egui::Key::Enter)) {
                    commit = true;
                }
            });

        if cancel {
            self.rename_target = None;
        }
        if commit {
            self.rename_target = None;
            let name = self.rename_text.clone();
            self.apply_rename(&path, &name);
        }
    }

    /// The floating card the app uses for feedback: a job in flight, or a
    /// short report of what just happened. It is never modal — the content
    /// stays usable underneath — and it goes away on its own.
    pub(super) fn notice_card(&mut self, ctx: &Context) {
        let lang = self.lang;
        let (title, detail, actions) = if let Some(job) = self.job.as_ref() {
            let text = if job.done == 0 {
                format!("{} {} item(s){}", job.prefix, job.total, job.tail)
            } else {
                format!(
                    "{} {} of {}{} — {}",
                    job.prefix, job.done, job.total, job.tail, job.last_name
                )
            };
            (text, None, Vec::new())
        } else {
            let Some(notice) = self.notice.as_ref() else {
                return;
            };
            (
                notice.title.clone(),
                notice.detail.clone(),
                notice.actions.clone(),
            )
        };

        egui::Area::new(egui::Id::new("notice_card"))
            .anchor(egui::Align2::CENTER_BOTTOM, [0.0, -14.0])
            .order(egui::Order::Middle)
            .show(ctx, |ui| {
                let visuals = &ctx.style().visuals;
                let frame = egui::Frame::new()
                    .fill(visuals.window_fill)
                    .stroke(visuals.widgets.noninteractive.bg_stroke)
                    .corner_radius(10.0)
                    .inner_margin(egui::Margin::symmetric(14, 10));
                frame.show(ui, |ui| {
                    ui.set_max_width(460.0);
                    ui.horizontal(|ui| {
                        ui.label(egui::RichText::new(&title).strong());
                        // All results can be dismissed; the progress card
                        // stays visible until its worker finishes.
                        if self.job.is_none() {
                            ui.with_layout(
                                egui::Layout::right_to_left(egui::Align::Center),
                                |ui| {
                                    let resp = ui.small_button(super::i18n::tr(lang, "Dismiss").as_ref());
                                    theme::note_rect(ui, &super::i18n::tr(lang, "Dismiss"), resp.rect);
                                    if resp.clicked() {
                                        self.notice = None;
                                    }
                                },
                            );
                        }
                    });
                    if let Some(detail) = &detail {
                        ui.label(egui::RichText::new(detail).weak());
                    }
                    if !actions.is_empty() {
                        ui.horizontal(|ui| {
                            for action in actions {
                                let label = match &action {
                                    NoticeAction::Reveal(_) => super::i18n::tr(lang, "Show in Finder").into_owned(),
                                    NoticeAction::Retry(_) => super::i18n::tr(lang, "Retry").into_owned(),
                                };
                                let resp = ui.button(&label);
                                theme::note_rect(ui, &label, resp.rect);
                                if resp.clicked() {
                                    match action {
                                        NoticeAction::Reveal(path) => {
                                            crate::panels::reveal_in_finder(&path);
                                        }
                                        NoticeAction::Retry(op) => {
                                            self.notice = None;
                                            self.start_job(op);
                                        }
                                    }
                                    self.notice = None;
                                }
                            }
                        });
                    }
                });
            });
    }

    pub(super) fn transfer_window(&mut self, ctx: &Context) {
        let lang = self.lang;
        let Some(pending) = self.transfer.clone() else {
            return;
        };
        let mut apply = false;
        let mut cancel = false;
        let title = if pending.copy {
            super::i18n::tr(lang, "Copy to Folder").into_owned()
        } else {
            super::i18n::tr(lang, "Move to Folder").into_owned()
        };
        egui::Window::new(title)
            .collapsible(false)
            .resizable(false)
            .anchor(egui::Align2::CENTER_CENTER, [0.0, 0.0])
            .show(ctx, |ui| {
                ui.label(self.fmt("{n} item(s)", &[("n", &pending.paths.len().to_string())]));
                let response = ui.add(
                    egui::TextEdit::singleline(&mut self.transfer.as_mut().unwrap().dest)
                        .desired_width(320.0)
                        .cursor_at_end(true),
                );
                self.text_field_ids.push(response.id);
                response.request_focus();
                ui.add_space(8.0);
                ui.horizontal(|ui| {
                    let label = if pending.copy { super::i18n::tr(lang, "Copy").into_owned() } else { super::i18n::tr(lang, "Move").into_owned() };
                    if ui.button(label).clicked() {
                        apply = true;
                    }
                    if ui.button(super::i18n::tr(lang, "Cancel").as_ref()).clicked() {
                        cancel = true;
                    }
                });
                if response.lost_focus() && ui.input(|i| i.key_pressed(egui::Key::Enter)) {
                    apply = true;
                }
            });

        if cancel {
            self.transfer = None;
        }
        if apply {
            let dest = self
                .transfer
                .as_ref()
                .map(|pending| pending.dest.clone())
                .unwrap_or_default();
            self.transfer = None;
            let dest = PathBuf::from(dest.trim());
            self.start_job(FileOp::Transfer {
                paths: pending.paths,
                dest,
                copy: pending.copy,
            });
        }
    }

    /// The built-in confirmation dialog, shown where no native alert is
    /// available. It reuses the alert's own text, so the fallback and the
    /// native alert cannot drift apart.
    pub(super) fn confirm_trash_window(&mut self, ctx: &Context) {
        let lang = self.lang;
        let Some(paths) = self.confirm_trash.clone() else {
            return;
        };
        let detail = crate::alerts::trash_alert_text(self.lang, &paths).1;
        egui::Window::new(super::i18n::tr(lang, "Move to Trash").as_ref())
            .collapsible(false)
            .resizable(false)
            .anchor(egui::Align2::CENTER_CENTER, [0.0, 0.0])
            .show(ctx, |ui| {
                ui.label(&detail);
                ui.add_space(8.0);
                ui.horizontal(|ui| {
                    if ui.button(super::i18n::tr(lang, "Move to Trash").as_ref()).clicked() {
                        self.confirm_trash = None;
                        self.trash_now(paths);
                    }
                    if ui.button(super::i18n::tr(lang, "Cancel").as_ref()).clicked() {
                        self.confirm_trash = None;
                    }
                });
            });
    }
}
