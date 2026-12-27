use super::{
    App, Draft, EXPANDED_IMAGE_HEIGHT, EXPANDED_TEXT_HEIGHT, MAX_RENDER, Message, THUMBNAIL_HEIGHT,
};
use crate::fl;
use crate::history::{Entry, Kind, MAX_ENTRY_BYTES, UndoError, rel_time};
use crate::i18n::{action_label, kind_label};
use cosmic::iced::core::widget::Id as TextInputId;
use cosmic::iced::{Alignment, Length};
use cosmic::widget::{self, icon, image};
use cosmic::{Element, theme};
use std::collections::HashMap;

fn tool<'a>(
    label: impl Into<String>,
    name: impl Into<String>,
    action: impl Into<Option<Message>>,
) -> Element<'a, Message> {
    widget::button::custom(widget::text::body(label.into()))
        .padding([5, 9])
        .name(name.into())
        .on_press_maybe(action.into())
        .class(theme::Button::Text)
        .into()
}

fn direction() -> Alignment {
    use i18n_embed::LanguageLoader;
    if matches!(
        crate::i18n::LANGUAGE_LOADER
            .current_language()
            .language
            .as_str(),
        "ar" | "he"
    ) {
        Alignment::End
    } else {
        Alignment::Start
    }
}

fn entry_caption(entry: &Entry) -> String {
    let time = rel_time(entry.ts);
    let time = if time == "now" { fl!("time-now") } else { time };
    let kind = kind_label(crate::search::index(entry).kind);
    format!("{kind} · {time} {}", entry.name)
}

fn step_button(id: &str, on_press: Message) -> Element<'static, Message> {
    widget::button::custom(icon::from_name(id).size(14).symbolic(true))
        .on_press(on_press)
        .class(theme::Button::Text)
        .into()
}

fn pin_icon(pinned: bool) -> widget::icon::Named {
    if pinned {
        icon::from_name("starred-symbolic")
    } else {
        icon::from_name("non-starred-symbolic")
    }
}

fn expanded_actions(entry: &Entry) -> Element<'static, Message> {
    let mut actions = widget::row::with_capacity(4).spacing(4);
    actions = actions.push(
        widget::button::text(fl!("copy"))
            .on_press(Message::Copy(entry.id.clone()))
            .class(theme::Button::Suggested),
    );
    actions = actions.push(widget::text::caption(entry_caption(entry)));
    actions = actions.push(widget::space::horizontal().width(Length::Fill));
    actions = actions.push(
        widget::button::custom(icon::from_name("pan-up-symbolic").size(16).symbolic(true))
            .name(fl!("expand"))
            .on_press(Message::ToggleExpand(entry.id.clone()))
            .class(theme::Button::Text),
    );
    actions = actions.push(
        widget::button::custom(pin_icon(entry.pinned))
            .name(fl!("pin"))
            .on_press(Message::TogglePin(entry.id.clone()))
            .class(theme::Button::Text),
    );
    actions = actions.push(
        widget::button::custom(
            icon::from_name("edit-delete-symbolic")
                .size(16)
                .symbolic(true),
        )
        .name(fl!("delete"))
        .on_press(Message::Delete(entry.id.clone()))
        .class(theme::Button::Text),
    );

    actions.align_y(Alignment::Center).into()
}

fn stepper(label: String, message: fn(i32) -> Message) -> Element<'static, Message> {
    widget::row::with_capacity(3)
        .push(step_button("list-remove-symbolic", message(-1)))
        .push(widget::text::caption(label))
        .push(step_button("list-add-symbolic", message(1)))
        .align_y(Alignment::Center)
        .spacing(4)
        .into()
}

impl App {
    pub(super) fn editor<'a>(&'a self, d: &'a Draft) -> Element<'a, Message> {
        let t = d.content.text();
        let mut actions = widget::column::with_capacity(10);
        for group in crate::actions::ACTIONS.chunks(3) {
            actions = actions.push(group.iter().fold(widget::row::with_capacity(3), |r, &a| {
                r.push(
                    widget::button::text(action_label(a))
                        .width(Length::Fill)
                        .height(Length::Shrink)
                        .padding([6, 4])
                        .on_press(Message::Transform(a)),
                )
            }));
        }
        let content =
            widget::column::with_capacity(8)
                .push(
                    widget::row::with_capacity(3)
                        .push(widget::button::text("←").on_press(Message::Escape))
                        .push(widget::button::text(fl!("copy")).on_press(Message::CopyDraft))
                        .push_maybe(crate::actions::link(&t).map(|_| {
                            widget::button::text(fl!("open-link")).on_press(Message::OpenLink)
                        })),
                )
                .push(
                    widget::TextEditor::new(&d.content)
                        .on_action(Message::Input)
                        .height(Length::Fixed(142.)),
                )
                .push(widget::text::caption(format!(
                    "{} {} · {} {}",
                    if d.error { "⚠" } else { "" },
                    t.split_whitespace().count(),
                    t.chars().count(),
                    fl!("counts")
                )))
                .push(widget::scrollable(actions).height(Length::Fixed(140.)))
                .push(widget::text_input(fl!("snippet"), &d.name).on_input(Message::Name))
                .push(widget::text_input(fl!("tags"), &d.tags).on_input(Message::Tags))
                .push_maybe(self.parked.is_none().then(|| {
                    widget::button::text(fl!("save-snippet")).on_press(Message::SaveSnippet)
                }))
                .spacing(5)
                .padding(8)
                .width(Length::Fixed(400.));
        self.core.applet.popup_container(content).into()
    }

    fn search_footer(&self) -> Element<'_, Message> {
        let stats = if self.parked.is_some() {
            fl!("temporary")
        } else {
            fl!(
                "stats",
                items = self.history.total(),
                pinned = self.history.pinned_count(),
            )
        };

        let mut footer = widget::row::with_capacity(5)
            .push_maybe(
                self.retry
                    .as_ref()
                    .filter(|_| self.pending.is_none())
                    .map(|_| tool(format!("⚠ {}", fl!("retry")), fl!("retry"), Message::Retry)),
            )
            .push_maybe(
                (self.retry.is_none() || self.pending.is_some())
                    .then(|| widget::text::caption(stats)),
            )
            .push(widget::space::horizontal().width(Length::Fill))
            .align_y(Alignment::Center)
            .spacing(4);
        if !self.last_deleted.is_empty() {
            footer = footer.push(
                widget::button::custom(
                    icon::from_name("edit-undo-symbolic")
                        .size(14)
                        .symbolic(true),
                )
                .name(fl!("undo"))
                .on_press(Message::UndoDelete)
                .class(theme::Button::Text),
            );
        }
        footer
            .push(
                widget::button::custom(
                    icon::from_name("settings-symbolic").size(14).symbolic(true),
                )
                .name(fl!("settings"))
                .on_press(Message::ShowSettings(true))
                .class(theme::Button::Text),
            )
            .push(
                widget::button::text(fl!("clear"))
                    .on_press(Message::ClearHistory)
                    .class(theme::Button::Text),
            )
            .into()
    }

    fn filters(&self) -> Element<'_, Message> {
        [
            ("≡", ""),
            ("★", "is:pinned "),
            ("▧", "type:image "),
            ("↗", "type:url "),
            ("{}", "type:code "),
            ("◷", "today "),
        ]
        .into_iter()
        .fold(widget::row::with_capacity(8), |row, (label, q)| {
            row.push(tool(
                label,
                if q.is_empty() {
                    fl!("history-section")
                } else {
                    q.into()
                },
                Message::Search(q.into()),
            ))
        })
        .push(tool(
            if self.conceal { "◉" } else { "◌" },
            fl!("hide"),
            Message::Conceal,
        ))
        .push_maybe(
            self.capture
                .paused()
                .then(|| tool("▶", fl!("resume"), Message::PauseCapture(false))),
        )
        .into()
    }

    fn mark_positions(&self) -> HashMap<&str, usize> {
        self.marked
            .iter()
            .enumerate()
            .map(|(i, id)| (id.as_str(), i + 1))
            .collect()
    }

    fn merge_options(
        &self,
        visible: &[&Entry],
        mut remaining: HashMap<&str, usize>,
    ) -> [Option<&'static str>; 2] {
        if remaining.is_empty() {
            return [None; 2];
        }
        let gaps = remaining.len() - 1;
        let mut text_bytes = 0;
        // Reuse the rendered rows first. Filtered or off-page marks need at most
        // one more pass, even when the entire history has been marked.
        let history = (0..self.history.total()).filter_map(|i| self.history.at(i));
        for entry in visible.iter().copied().chain(history) {
            if remaining.remove(entry.id.as_str()).is_some() {
                text_bytes += entry.text.len();
                if entry.kind != Kind::Text || text_bytes > MAX_ENTRY_BYTES {
                    return [None; 2];
                }
                if remaining.is_empty() {
                    return ["\n", ", "].map(|separator| {
                        (text_bytes + gaps * separator.len() <= MAX_ENTRY_BYTES)
                            .then_some(separator)
                    });
                }
            }
        }
        [None; 2]
    }

    fn edit_toolbar(
        &self,
        selected: Option<Kind>,
        [newline, comma]: [Option<&'static str>; 2],
    ) -> Element<'_, Message> {
        widget::row::with_capacity(7)
            .push(tool(
                "✎",
                fl!("edit"),
                (selected == Some(Kind::Text)).then_some(Message::Edit),
            ))
            .push(tool("+", fl!("snippet"), Message::NewSnippet))
            .push(tool(
                "★Aa",
                fl!("snippet"),
                Message::Search("is:snippet ".into()),
            ))
            .push(
                widget::button::text(format!("☑ {}", self.marked.len()))
                    .on_press_maybe(selected.map(|_| Message::Mark)),
            )
            .push_maybe((!self.marked.is_empty()).then(|| tool("▶1", fl!("next"), Message::Next)))
            .push_maybe(newline.map(|s| tool("↵", "↵", Message::Merge(s))))
            .push_maybe(comma.map(|s| tool(",", ",", Message::Merge(s))))
            .into()
    }

    pub(super) fn search_view(&self) -> Element<'_, Message> {
        let visible = self.visible();

        let mut list = widget::column::with_capacity(visible.len().min(MAX_RENDER));
        if visible.is_empty() {
            let message = if self.search.trim().is_empty() {
                fl!("no-history")
            } else {
                fl!("no-matches")
            };
            list = list.push(
                widget::container(widget::text::body(message))
                    .align_x(Alignment::Center)
                    .width(Length::Fill)
                    .padding(16),
            );
        }

        let positions = self.mark_positions();
        let mut selection = None;
        for entry in &visible {
            let selected = self.selected.as_ref() == Some(&entry.id);
            if selected {
                selection = Some(entry.kind);
            }
            if !self.conceal && self.expanded.as_deref() == Some(entry.id.as_str()) {
                list = list.push(self.expanded_row(entry));
            } else {
                list = list.push(
                    widget::container(self.preview_row(
                        entry,
                        selected,
                        positions.get(entry.id.as_str()).copied(),
                    ))
                    .height(Length::Fixed(72.0)),
                );
            }
        }

        let content = widget::column::with_capacity(6)
            .push(
                widget::text_input(fl!("search-placeholder"), &self.search)
                    .id(self.search_id.clone())
                    .on_input(Message::Search)
                    .width(Length::Fill),
            )
            .push(self.filters())
            .push(
                widget::scrollable(list)
                    .id(TextInputId::new("results"))
                    .width(Length::Fill)
                    .height(Length::Fixed(340.0)),
            )
            .push(widget::divider::horizontal::default())
            .push(self.edit_toolbar(selection, self.merge_options(&visible, positions)))
            .push_maybe(self.undo_error.as_ref().map(|error| {
                let reason = match error {
                    UndoError::SnippetConflict => fl!("undo-snippet-conflict"),
                    UndoError::ImageLimit => fl!("undo-image-limit"),
                };
                widget::text::caption(reason).width(Length::Fill)
            }))
            .push(self.search_footer())
            .spacing(8)
            .padding(8)
            // Fixed root size: autosize measures 1x1 when every child is
            // Fill/Shrink, which renders the popup invisibly small.
            .width(Length::Fixed(400.0));

        self.core.applet.popup_container(content).into()
    }

    fn preview_content(&self, entry: &Entry) -> Element<'_, Message> {
        if self.conceal {
            Element::from(widget::text::body("••••••"))
        } else {
            match entry.kind {
                Kind::Image if entry.memory_image.is_some() => {
                    Element::from(widget::text::body(format!(
                        "▧  {} B",
                        entry.memory_image.as_ref().map_or(0, |b| b.len())
                    )))
                }
                Kind::Image => Element::from(
                    widget::image(image::Handle::from_path(
                        crate::history::image_path(
                            &crate::history::data_dir(),
                            entry.image.as_deref(),
                        )
                        .unwrap_or_default(),
                    ))
                    .height(Length::Fixed(THUMBNAIL_HEIGHT)),
                ),
                Kind::Text => widget::column::with_capacity(2)
                    .push(
                        widget::text::body(format!(
                            "\u{2068}{}\u{2069}",
                            crate::search::preview(entry, &self.search)
                        ))
                        .wrapping(cosmic::iced::widget::text::Wrapping::None),
                    )
                    .push(widget::text::caption(entry_caption(entry)))
                    .into(),
            }
        }
    }

    fn preview_row(
        &self,
        entry: &Entry,
        selected: bool,
        position: Option<usize>,
    ) -> Element<'_, Message> {
        let kind = crate::search::index(entry).kind;
        let icon = match kind {
            "url" => "↗",
            "image" => "▧",
            "email" => "@",
            "json" => "{}",
            "code" => "</>",
            "color" => "■",
            "command" => "$",
            "path" => "/",
            _ => "Aa",
        };
        let badge = position.map_or_else(|| icon.to_string(), |i| format!("✓{i}"));
        let color = if !self.conceal && kind == "color" {
            crate::search::swatch(&entry.text)
        } else {
            None
        };
        widget::row::with_capacity(4)
            .push(
                widget::button::custom(
                    widget::container(
                        widget::row::with_capacity(2)
                            .spacing(6)
                            .align_y(Alignment::Center)
                            .push(
                                widget::text::caption(if self.conceal {
                                    "•".into()
                                } else {
                                    badge
                                })
                                .class(color.map_or_default(theme::Text::from)),
                            )
                            .push(self.preview_content(entry)),
                    )
                    .align_x(direction())
                    .width(Length::Fill),
                )
                .on_press(Message::Copy(entry.id.clone()))
                .class(if selected {
                    theme::Button::Standard
                } else {
                    theme::Button::Text
                })
                .width(Length::Fill),
            )
            .push(
                widget::button::custom(pin_icon(entry.pinned))
                    .name(fl!("pin"))
                    .on_press(Message::TogglePin(entry.id.clone()))
                    .class(theme::Button::Text),
            )
            .push(
                widget::button::custom(
                    icon::from_name("pan-down-symbolic").size(16).symbolic(true),
                )
                .name(fl!("expand"))
                .on_press_maybe((!self.conceal).then(|| Message::ToggleExpand(entry.id.clone())))
                .class(theme::Button::Text),
            )
            .push(
                widget::button::custom(
                    icon::from_name("edit-delete-symbolic")
                        .size(16)
                        .symbolic(true),
                )
                .name(fl!("delete"))
                .on_press(Message::Delete(entry.id.clone()))
                .class(theme::Button::Text),
            )
            .align_y(Alignment::Center)
            .spacing(4)
            .into()
    }

    fn expanded_row(&self, entry: &Entry) -> Element<'_, Message> {
        let mut body = widget::column::with_capacity(2).spacing(4);
        match entry.kind {
            Kind::Image if entry.memory_image.is_some() => {
                if let Some(bytes) = &entry.memory_image {
                    body = body.push(
                        widget::image(image::Handle::from_bytes(bytes.to_vec()))
                            .height(Length::Fixed(EXPANDED_IMAGE_HEIGHT)),
                    );
                }
            }
            Kind::Image => {
                if let Some(path) =
                    crate::history::image_path(&crate::history::data_dir(), entry.image.as_deref())
                {
                    for group in ["HEX", "OCR", "QR", "PNG", "JPEG", "½ PNG"].chunks(3) {
                        body = body.push(group.iter().fold(
                            widget::row::with_capacity(3),
                            |r, &action| {
                                r.push(
                                    widget::button::text(action)
                                        .on_press(Message::Picture(entry.id.clone(), action)),
                                )
                            },
                        ));
                    }
                    body = body.push(
                        widget::image(image::Handle::from_path(path))
                            .height(Length::Fixed(EXPANDED_IMAGE_HEIGHT)),
                    );
                }
            }
            Kind::Text => {
                if self.expanded_html
                    && let Some(html) = &entry.html
                {
                    body = body.push(
                        widget::scrollable(widget::text::body(html.clone()))
                            .height(Length::Fixed(EXPANDED_TEXT_HEIGHT)),
                    );
                } else {
                    body = body.push(
                        widget::scrollable(widget::text::body(entry.text.clone()))
                            .height(Length::Fixed(EXPANDED_TEXT_HEIGHT)),
                    );
                }
                if entry.html.is_some() {
                    let label = if self.expanded_html {
                        fl!("show-text")
                    } else {
                        fl!("show-html")
                    };
                    body = body.push(
                        widget::button::text(label)
                            .on_press(Message::ToggleHtmlView)
                            .class(theme::Button::Text),
                    );
                }
            }
        }
        widget::column::with_capacity(2)
            .push(body)
            .push(expanded_actions(entry))
            .push(widget::divider::horizontal::default())
            .spacing(4)
            .into()
    }

    fn ignore_patterns(&self) -> Element<'_, Message> {
        let mut patterns = widget::column::with_capacity(self.config.ignore_patterns.len() + 2);
        for pattern in &self.config.ignore_patterns {
            patterns = patterns.push(
                widget::row::with_capacity(2)
                    .push(widget::text::caption(pattern.clone()).width(Length::Fill))
                    .push(
                        widget::button::custom(
                            icon::from_name("window-close-symbolic")
                                .size(14)
                                .symbolic(true),
                        )
                        .on_press(Message::IgnoreRemove(pattern.clone()))
                        .class(theme::Button::Text),
                    )
                    .align_y(Alignment::Center),
            );
        }
        patterns = patterns.push(
            widget::row::with_capacity(2)
                .push(
                    widget::text_input(fl!("ignore-placeholder"), &self.settings.ignore_input)
                        .on_input(Message::IgnoreInput)
                        .on_submit(|_| Message::IgnoreAdd)
                        .width(Length::Fill),
                )
                .push(step_button("list-add-symbolic", Message::IgnoreAdd))
                .align_y(Alignment::Center),
        );
        patterns = patterns.push(widget::text::caption(fl!("ignore-hint")).width(Length::Fill));

        patterns.into()
    }

    fn data_settings(&self) -> Element<'_, Message> {
        let mut data = widget::column::with_capacity(3).spacing(4);
        let (text, images) = self.history.usage();
        data = data
            .push(widget::text::caption(format!("Aa {text} B · ▧ {images} B")))
            .push(
                widget::row::with_capacity(2)
                    .push(
                        widget::button::text(format!("▧ {}d", self.config.image_days))
                            .on_press(Message::ImageDays),
                    )
                    .push(
                        widget::button::text(format!("▧ ×{}", self.config.image_count))
                            .on_press(Message::ImageCount),
                    ),
            )
            .push(
                widget::row::with_capacity(2)
                    .push(
                        widget::button::text(format!("{} 15m", fl!("clear")))
                            .on_press(Message::Clean(true)),
                    )
                    .push(
                        widget::button::text(format!("{} >1MB / 80kB", fl!("clear")))
                            .on_press(Message::Clean(false)),
                    ),
            )
            .push(
                widget::button::text(format!(
                    "{} {}",
                    fl!("temporary"),
                    if self.parked.is_some() { "■" } else { "15m" }
                ))
                .on_press(Message::Temporary),
            );
        if self.parked.is_none() {
            data = data.push(
                widget::button::custom(
                    widget::row::with_capacity(2)
                        .push(
                            icon::from_name("document-save-symbolic")
                                .size(14)
                                .symbolic(true),
                        )
                        .push(widget::text::body(fl!("export-history")))
                        .spacing(8),
                )
                .on_press(Message::Export)
                .class(theme::Button::Text),
            );
        }
        if self.parked.is_none() && self.settings.purge_armed {
            data = data
                .push(widget::text::caption(fl!("confirm-purge-history")))
                .push(widget::button::text(fl!("purge-history")).on_press(Message::ConfirmPurge))
                .push(
                    widget::button::text(fl!("cancel-purge-history"))
                        .on_press(Message::CancelPurge),
                );
        } else if self.parked.is_none() {
            data =
                data.push(widget::button::text(fl!("purge-history")).on_press(Message::ArmPurge));
        }
        if let Some(msg) = &self.settings.purge_msg {
            data = data.push(widget::text::caption(msg.clone()));
        }
        if let Some(msg) = &self.settings.export_msg {
            data = data.push(widget::text::caption(msg.clone()));
        }
        data = data.push(widget::text::caption(fl!(
            "stats",
            items = self.history.total(),
            pinned = self.history.pinned_count(),
        )));

        data.into()
    }

    pub(super) fn settings_view(&self) -> Element<'_, Message> {
        let poll_label = fl!("poll-label", ms = self.config.poll_ms);
        let expire_label = match self.config.expire_days {
            0 => fl!("expire-never"),
            n => fl!("expire-days", days = n),
        };

        widget::column::with_capacity(6)
            .push(
                widget::row::with_capacity(2)
                    .push(
                        widget::button::custom(
                            icon::from_name("go-previous-symbolic")
                                .size(16)
                                .symbolic(true),
                        )
                        .on_press(Message::ShowSettings(false))
                        .class(theme::Button::Text),
                    )
                    .push(widget::text::body(fl!("settings")))
                    .align_y(Alignment::Center)
                    .spacing(4),
            )
            .push(
                widget::scrollable(
                    widget::column::with_capacity(4)
                        .push(
                            widget::settings::section()
                                .title(fl!("history-section"))
                                .add(widget::settings::item(
                                    fl!("max-entries"),
                                    stepper(
                                        self.config.history_size.to_string(),
                                        Message::HistorySize,
                                    ),
                                ))
                                .add(widget::settings::item(
                                    fl!("expire-after"),
                                    stepper(expire_label, Message::ExpireDays),
                                )),
                        )
                        .push(
                            widget::settings::section()
                                .title(fl!("capture-section"))
                                .add(widget::settings::item(
                                    fl!("poll-rate"),
                                    stepper(poll_label, Message::PollRate),
                                ))
                                .add(widget::settings::item(
                                    fl!("save-images"),
                                    widget::toggler(self.config.capture_images)
                                        .on_toggle(Message::ToggleImages),
                                ))
                                .add(widget::settings::item(
                                    fl!("capture-primary"),
                                    widget::toggler(self.config.capture_primary)
                                        .on_toggle(Message::TogglePrimary),
                                )),
                        )
                        .push(
                            widget::settings::section()
                                .title(fl!("privacy-section"))
                                .add(widget::settings::item(
                                    fl!("pause-capture"),
                                    widget::toggler(self.capture.paused())
                                        .on_toggle(Message::PauseCapture),
                                ))
                                .add([5u64, 15, 30, 60].into_iter().fold(
                                    widget::row::with_capacity(4),
                                    |r, n| {
                                        r.push(
                                            widget::button::text(format!("{n}m"))
                                                .on_press(Message::PauseFor(n)),
                                        )
                                    },
                                ))
                                .add(self.ignore_patterns()),
                        )
                        .push(
                            widget::settings::section()
                                .title(fl!("data-section"))
                                .add(self.data_settings()),
                        )
                        .spacing(8),
                )
                .height(Length::Fixed(430.0)),
            )
            .spacing(8)
            .padding(8)
            .width(Length::Fixed(400.0))
            .into()
    }
}

#[cfg(test)]
mod tests {
    use super::{App, MAX_ENTRY_BYTES, MAX_RENDER};

    fn options(app: &App) -> [Option<&'static str>; 2] {
        app.merge_options(&app.visible(), app.mark_positions())
    }

    fn mark_text(app: &mut App, text: String) {
        assert!(app.history.add_text(text, None, &[]));
        app.marked.push(app.history.at(0).unwrap().id.clone());
    }

    #[test]
    fn merge_options_count_utf8_bytes_and_each_gap() {
        let both = [Some("\n"), Some(", ")];
        let newline = [Some("\n"), None];
        for (room, expected) in [(0, [None; 2]), (1, newline), (2, both)] {
            let mut app = App::default();
            assert_eq!(options(&app), [None; 2]);
            let first = "é".repeat(25_000);
            let last = "b".repeat(MAX_ENTRY_BYTES - first.len() - room);
            mark_text(&mut app, first);
            mark_text(&mut app, last);
            app.reconcile();
            assert_eq!(options(&app), expected);
        }

        let mut app = App::default();
        mark_text(&mut app, "é".repeat(MAX_ENTRY_BYTES / 2));
        app.reconcile();
        assert_eq!(options(&app), both);
        mark_text(&mut app, "x".into());
        app.reconcile();
        assert_eq!(options(&app), [None; 2]);

        let mut app = App::default();
        mark_text(&mut app, "a".repeat(MAX_ENTRY_BYTES - 5));
        mark_text(&mut app, "b".into());
        mark_text(&mut app, "c".into());
        app.search = "c".into();
        app.reconcile();
        assert_eq!(app.visible().len(), 1);
        assert_eq!(options(&app), newline);
    }

    #[test]
    fn merge_options_reject_visible_filtered_and_off_page_images() {
        let mut app = App::default();
        assert!(app.history.add_volatile_image(vec![1, 2, 3]));
        app.marked.push(app.history.at(0).unwrap().id.clone());
        mark_text(&mut app, "visible".into());
        app.reconcile();
        assert_eq!(options(&app), [None; 2]);

        app.search = "type:text".into();
        app.reconcile();
        assert_eq!(app.visible().len(), 1);
        assert_eq!(options(&app), [None; 2]);

        app.search.clear();
        app.selected = None;
        for i in 0..MAX_RENDER {
            assert!(app.history.add_text(format!("dummy {i}"), None, &[]));
        }
        app.reconcile();
        assert_eq!(app.visible().len(), MAX_RENDER);
        assert!(app.visible().iter().all(|e| !app.marked.contains(&e.id)));
        assert_eq!(options(&app), [None; 2]);
        app.marked.remove(0);
        assert_eq!(options(&app), [Some("\n"), Some(", ")]);
    }
}
