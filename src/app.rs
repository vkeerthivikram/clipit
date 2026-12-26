use cosmic::cosmic_config::{self, CosmicConfigEntry, cosmic_config_derive::CosmicConfigEntry};
use cosmic::iced::core::widget::Id as TextInputId;
use cosmic::iced::event::{Event as IcedEvent, listen_with};
use cosmic::iced::futures::SinkExt;
use cosmic::iced::keyboard::{Event as KeyEvent, Key, key::Named};
use cosmic::iced::platform_specific::shell::wayland::commands::popup::{destroy_popup, get_popup};
use cosmic::iced::{Alignment, Length, Limits, Subscription};
use cosmic::iced::{Task, window::Id};
use cosmic::widget::{self, icon, image, text_input};
use cosmic::{Element, theme};
use std::io::Read;

use crate::clipboard::{self, Clip};
use crate::fl;
use crate::history::{Entry, History, Kind, ensure_private_dir, rel_time, write_private};

pub const APP_ID: &str = "dev.clipit.Clipit";

/// Do not render more rows than this in the popup; search narrows the rest.
const MAX_RENDER: usize = 200;

const SIZE_PRESETS: [usize; 6] = [50, 100, 250, 500, 1000, 10000];
const POLL_PRESETS: [u64; 4] = [300, 800, 1500, 3000];
const EXPIRY_INTERVAL: std::time::Duration = std::time::Duration::from_secs(60);
const EXPIRE_PRESETS: [u64; 4] = [0, 1, 7, 30];
const EXPANDED_TEXT_HEIGHT: f32 = 160.0;
const EXPANDED_IMAGE_HEIGHT: f32 = 240.0;
const THUMBNAIL_HEIGHT: f32 = 56.0;

#[derive(Clone, Debug, CosmicConfigEntry, Eq, PartialEq)]
#[version = 4]
pub struct Config {
    pub image_days: u64,
    pub image_count: usize,
    pub history_size: usize,
    pub poll_ms: u64,
    pub expire_days: u64,
    pub capture_images: bool,
    pub capture_primary: bool,
    pub ignore_patterns: Vec<String>,
}

impl Default for Config {
    fn default() -> Self {
        Self {
            image_days: 0,
            image_count: 0,
            history_size: 500,
            poll_ms: 800,
            expire_days: 0,
            capture_images: true,
            capture_primary: false,
            ignore_patterns: Vec::new(),
        }
    }
}

#[derive(Debug, Clone)]
pub enum Message {
    Temporary,
    Clean(bool),
    ImageDays,
    ImageCount,
    Picture(String, &'static str),
    PictureReady(Id, String, Option<String>),
    TogglePopup,
    Edit,
    Input(widget::text_editor::Action),
    Name(String),
    Tags(String),
    SaveSnippet,
    Transform(&'static str),
    CopyDraft,
    Mark,
    Merge(&'static str),
    Next,
    OpenLink,
    NewSnippet,
    PopupClosed(Id),
    Escape,
    Config(Config),
    ClipboardContent(u64, Clip),
    ExpiryTick,
    PauseCapture(bool),
    PauseFor(u64),
    Conceal,
    PinSelected,
    ArmPurge,
    CancelPurge,
    ConfirmPurge,
    Copy(String),
    Copied(Option<u64>),
    Delete(String),
    UndoDelete,
    TogglePin(String),
    ToggleExpand(String),
    ClearHistory,
    Search(String),
    NavUp,
    NavDown,
    Activate(bool),
    Retry,
    ShowSettings(bool),
    HistorySize(i32),
    PollRate(i32),
    ExpireDays(i32),
    ToggleImages(bool),
    TogglePrimary(bool),
    ToggleHtmlView,
    IgnoreInput(String),
    IgnoreAdd,
    IgnoreRemove(String),
    Export,
}

#[derive(Default)]
struct Draft {
    content: widget::text_editor::Content<cosmic::Renderer>,
    name: String,
    tags: String,
    old: Option<String>,
    error: bool,
}
impl Draft {
    fn new(text: &str) -> Self {
        Self {
            content: widget::text_editor::Content::with_text(text),
            ..Self::default()
        }
    }
}
pub struct App {
    parked: Option<(History, std::time::Instant)>,
    draft: Option<Draft>,
    marked: Vec<String>,
    advancing: bool,
    retry_queue: bool,
    core: cosmic::Core,
    popup: Option<Id>,
    config: Config,
    history: History,
    search: String,
    search_id: TextInputId,
    /// Hash of content we just placed on the clipboard, so the watcher
    /// does not re-record our own copy. Stays set until fresh external
    /// content arrives, so both clipboard targets are suppressed.
    last_set: Option<u64>,
    /// Entry id currently expanded to full view.
    expanded: Option<String>,
    /// Whether the expanded entry shows its HTML source instead of text.
    expanded_html: bool,
    /// Stable history ID selected by keyboard or mouse.
    selected: Option<String>,
    results: Vec<usize>,
    current: usize,
    pending: Option<(String, Option<Id>)>,
    retry: Option<(String, bool)>,
    /// Recently deleted entries for undo, newest delete first.
    last_deleted: Vec<Entry>,
    show_settings: bool,
    ignore_input: String,
    export_msg: Option<String>,
    capture_paused: bool,
    resume_at: Option<std::time::Instant>,
    conceal: bool,
    capture_epoch: u64,
    retention_dirty: bool,
    purge_armed: bool,
    purge_msg: Option<String>,
}

fn tool<'a>(
    label: impl Into<String>,
    name: impl Into<String>,
    action: Message,
) -> Element<'a, Message> {
    widget::button::custom(widget::text::body(label.into()))
        .padding([5, 9])
        .name(name.into())
        .on_press(action)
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
fn localized_time(entry: &Entry) -> String {
    let time = rel_time(entry.ts);
    if time == "now" { fl!("time-now") } else { time }
}

fn cycle<T: Copy + PartialEq + PartialOrd>(presets: &[T], current: T, direction: i32) -> T {
    let idx = presets
        .iter()
        .position(|p| *p >= current)
        .unwrap_or(presets.len() - 1);
    presets[idx
        .saturating_add_signed(direction as isize)
        .min(presets.len() - 1)]
}

fn step_button(id: &str, on_press: Message) -> Element<'static, Message> {
    widget::button::custom(icon::from_name(id).size(14).symbolic(true))
        .on_press(on_press)
        .class(theme::Button::Text)
        .into()
}

impl App {
    /// Entries visible in the popup (search filter + pin order + render cap).
    fn start(&self) -> usize {
        self.current
            .saturating_sub(MAX_RENDER / 2)
            .min(self.results.len().saturating_sub(MAX_RENDER))
    }
    fn visible(&self) -> Vec<&Entry> {
        self.results
            .iter()
            .skip(self.start())
            .take(MAX_RENDER)
            .filter_map(|&i| self.history.at(i))
            .collect()
    }
    fn write_config(&self) {
        if let Ok(context) = cosmic_config::Config::new(APP_ID, Config::VERSION) {
            let _ = self.config.write_entry(&context);
        }
    }

    fn editor<'a>(&'a self, d: &'a Draft) -> Element<'a, Message> {
        let t = d.content.text();
        let mut actions = widget::column::with_capacity(10);
        for group in crate::actions::ACTIONS.chunks(3) {
            actions = actions.push(group.iter().fold(widget::row::with_capacity(3), |r, &a| {
                r.push(widget::button::text(a).on_press(Message::Transform(a)))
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
    fn search_view(&self) -> Element<'_, Message> {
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

        for entry in &visible {
            if !self.conceal && self.expanded.as_deref() == Some(entry.id.as_str()) {
                list = list.push(self.expanded_row(entry));
            } else {
                list = list.push(
                    widget::container(
                        self.preview_row(entry, self.selected.as_ref() == Some(&entry.id)),
                    )
                    .height(Length::Fixed(72.0)),
                );
            }
        }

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
        footer = footer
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
            );

        let content = widget::column::with_capacity(4)
            .push(
                widget::text_input(fl!("search-placeholder"), &self.search)
                    .id(self.search_id.clone())
                    .on_input(Message::Search)
                    .width(Length::Fill),
            )
            .push(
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
                    self.capture_paused
                        .then(|| tool("▶", fl!("resume"), Message::PauseCapture(false))),
                ),
            )
            .push(
                widget::scrollable(list)
                    .id(TextInputId::new("results"))
                    .width(Length::Fill)
                    .height(Length::Fixed(340.0)),
            )
            .push(widget::divider::horizontal::default())
            .push(
                widget::row::with_capacity(7)
                    .push(tool("✎", fl!("edit"), Message::Edit))
                    .push(tool("+", fl!("snippet"), Message::NewSnippet))
                    .push(tool(
                        "★Aa",
                        fl!("snippet"),
                        Message::Search("is:snippet ".into()),
                    ))
                    .push(
                        widget::button::text(format!("☑ {}", self.marked.len()))
                            .on_press(Message::Mark),
                    )
                    .push_maybe(
                        (!self.marked.is_empty()).then(|| tool("▶1", fl!("next"), Message::Next)),
                    )
                    .push_maybe(
                        (!self.marked.is_empty()).then(|| tool("↵", "↵", Message::Merge("\n"))),
                    )
                    .push_maybe(
                        (!self.marked.is_empty()).then(|| tool(",", ",", Message::Merge(", "))),
                    ),
            )
            .push(footer)
            .spacing(8)
            .padding(8)
            // Fixed root size: autosize measures 1x1 when every child is
            // Fill/Shrink, which renders the popup invisibly small.
            .width(Length::Fixed(400.0));

        self.core.applet.popup_container(content).into()
    }

    fn preview_row(&self, entry: &Entry, selected: bool) -> Element<'_, Message> {
        let time = format!(
            "{} · {} {}",
            crate::search::index(entry).kind,
            localized_time(entry),
            entry.name
        );
        let content = if self.conceal {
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
                    .push_maybe((!time.is_empty()).then(|| widget::text::caption(time.clone())))
                    .into(),
            }
        };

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
        let badge = self
            .marked
            .iter()
            .position(|id| id == &entry.id)
            .map_or_else(|| icon.to_string(), |i| format!("✓{}", i + 1));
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
                            .push(content),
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
                .on_press(Message::ToggleExpand(entry.id.clone()))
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
        let time = format!(
            "{} · {} {}",
            crate::search::index(entry).kind,
            localized_time(entry),
            entry.name
        );
        let mut actions = widget::row::with_capacity(4).spacing(4);
        actions = actions.push(
            widget::button::text(fl!("copy"))
                .on_press(Message::Copy(entry.id.clone()))
                .class(theme::Button::Suggested),
        );
        if !time.is_empty() {
            actions = actions.push(widget::text::caption(time));
        }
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

        widget::column::with_capacity(2)
            .push(body)
            .push(actions.align_y(Alignment::Center))
            .push(widget::divider::horizontal::default())
            .spacing(4)
            .into()
    }

    fn settings_view(&self) -> Element<'_, Message> {
        let poll_label = fl!("poll-label", ms = self.config.poll_ms);
        let expire_label = match self.config.expire_days {
            0 => fl!("expire-never"),
            n => fl!("expire-days", days = n),
        };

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
                    widget::text_input(fl!("ignore-placeholder"), &self.ignore_input)
                        .on_input(Message::IgnoreInput)
                        .on_submit(|_| Message::IgnoreAdd)
                        .width(Length::Fill),
                )
                .push(step_button("list-add-symbolic", Message::IgnoreAdd))
                .align_y(Alignment::Center),
        );
        patterns = patterns.push(widget::text::caption(fl!("ignore-hint")).width(Length::Fill));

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
        if self.parked.is_none() && self.purge_armed {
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
        if let Some(msg) = &self.purge_msg {
            data = data.push(widget::text::caption(msg.clone()));
        }
        if let Some(msg) = &self.export_msg {
            data = data.push(widget::text::caption(msg.clone()));
        }
        data = data.push(widget::text::caption(fl!(
            "stats",
            items = self.history.total(),
            pinned = self.history.pinned_count(),
        )));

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
                                    widget::row::with_capacity(3)
                                        .push(step_button(
                                            "list-remove-symbolic",
                                            Message::HistorySize(-1),
                                        ))
                                        .push(widget::text::caption(format!(
                                            "{}",
                                            self.config.history_size
                                        )))
                                        .push(step_button(
                                            "list-add-symbolic",
                                            Message::HistorySize(1),
                                        ))
                                        .align_y(Alignment::Center)
                                        .spacing(4),
                                ))
                                .add(widget::settings::item(
                                    fl!("expire-after"),
                                    widget::row::with_capacity(3)
                                        .push(step_button(
                                            "list-remove-symbolic",
                                            Message::ExpireDays(-1),
                                        ))
                                        .push(widget::text::caption(expire_label))
                                        .push(step_button(
                                            "list-add-symbolic",
                                            Message::ExpireDays(1),
                                        ))
                                        .align_y(Alignment::Center)
                                        .spacing(4),
                                )),
                        )
                        .push(
                            widget::settings::section()
                                .title(fl!("capture-section"))
                                .add(widget::settings::item(
                                    fl!("poll-rate"),
                                    widget::row::with_capacity(3)
                                        .push(step_button(
                                            "list-remove-symbolic",
                                            Message::PollRate(-1),
                                        ))
                                        .push(widget::text::caption(poll_label))
                                        .push(step_button(
                                            "list-add-symbolic",
                                            Message::PollRate(1),
                                        ))
                                        .align_y(Alignment::Center)
                                        .spacing(4),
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
                                    widget::toggler(self.capture_paused)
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
                                .add(patterns),
                        )
                        .push(
                            widget::settings::section()
                                .title(fl!("data-section"))
                                .add(data),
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

    fn apply_retention(&mut self) {
        let changed = self
            .history
            .apply_limits(self.config.expire_days, self.config.history_size);
        let undo_expired = History::prune_undo(&mut self.last_deleted, self.config.expire_days);
        let image_expired =
            History::prune_image_undo(&mut self.last_deleted, self.config.image_days);
        let images = self
            .history
            .image_limits(self.config.image_days, self.config.image_count);
        if changed || undo_expired || image_expired || images || self.retention_dirty {
            self.retention_dirty = !self.history.save(&self.last_deleted);
        }
    }

    fn copy_entry(&mut self, id: &str, plain: bool) -> Task<cosmic::Action<Message>> {
        let Some(entry) = self.history.get(id) else {
            return Task::none();
        };
        if self.pending.is_some() {
            return Task::none();
        }
        self.selected = Some(id.to_owned());
        self.retry = Some((id.to_owned(), plain));
        let task = match entry.kind {
            Kind::Text => {
                let hash = clipboard::hash_text(&entry.text);
                let clip = Clip::Text {
                    text: entry.text.clone(),
                    html: if plain { None } else { entry.html.clone() },
                };
                tokio::task::spawn_blocking(move || clipboard::set_clipboard(&clip).then_some(hash))
            }
            Kind::Image if entry.memory_image.is_some() => {
                let data = entry.memory_image.clone();
                tokio::task::spawn_blocking(move || {
                    let bytes = data?.to_vec();
                    let hash = clipboard::hash_bytes(&bytes);
                    let format = clipboard::sniff_format(&bytes)?;
                    clipboard::set_clipboard(&Clip::Image { bytes, format }).then_some(hash)
                })
            }
            Kind::Image => {
                let Some(path) =
                    crate::history::image_path(&crate::history::data_dir(), entry.image.as_deref())
                else {
                    return Task::none();
                };
                // Hold the file open in case a history change removes the path
                // before the clipboard task reads it.
                let file = std::fs::File::open(path);
                tokio::task::spawn_blocking(move || {
                    match file.and_then(|file| {
                        let mut bytes = Vec::new();
                        file.take(crate::history::MAX_IMAGE_BYTES as u64 + 1)
                            .read_to_end(&mut bytes)?;
                        Ok(bytes)
                    }) {
                        Ok(bytes) => {
                            let hash = clipboard::hash_bytes(&bytes);
                            if bytes.len() > crate::history::MAX_IMAGE_BYTES {
                                return None;
                            }
                            let format = clipboard::sniff_format(&bytes)?;
                            clipboard::set_clipboard(&Clip::Image { bytes, format }).then_some(hash)
                        }
                        Err(why) => {
                            eprintln!("clipit: cannot read image: {why}");
                            None
                        }
                    }
                })
            }
        };
        self.reconcile();
        self.pending = Some((id.to_owned(), self.popup));
        Task::perform(
            async move { Message::Copied(task.await.ok().flatten()) },
            cosmic::Action::from,
        )
    }
    fn reconcile(&mut self) {
        let query = self.search.trim().to_lowercase();
        self.results = self.history.ranked(&query);
        self.current = self
            .results
            .iter()
            .position(|&i| {
                self.history
                    .at(i)
                    .is_some_and(|e| Some(&e.id) == self.selected.as_ref())
            })
            .unwrap_or_default();
        self.selected = self
            .results
            .get(self.current)
            .and_then(|&i| self.history.at(i))
            .map(|e| e.id.clone());
    }
}

fn pin_icon(pinned: bool) -> widget::icon::Named {
    if pinned {
        icon::from_name("starred-symbolic")
    } else {
        icon::from_name("non-starred-symbolic")
    }
}

/// Registers `Super+V -> clipit --toggle` in the COSMIC shortcuts config so
/// the popup can be opened globally. Idempotent; the binding shows up in
/// Settings → Keyboard where it can be changed or removed.
fn register_shortcut() {
    use cosmic_config::{ConfigGet, ConfigSet};
    use cosmic_settings_config::shortcuts::{self, Action, Binding, Shortcuts};
    use std::str::FromStr;

    const COMMAND: &str = "clipit --toggle";
    let Ok(context) = shortcuts::context() else {
        eprintln!("clipit: cannot open shortcuts config context");
        return;
    };
    let mut custom: Shortcuts = match context.get("custom") {
        Ok(v) => v,
        Err(cosmic_config::Error::NotFound) => Shortcuts::default(),
        Err(_) => return,
    };
    if custom
        .0
        .values()
        .any(|action| matches!(action, Action::Spawn(command) if command == COMMAND))
    {
        return;
    }
    match Binding::from_str("Super+V") {
        Ok(binding) => {
            if shortcuts::shortcuts(&context).0.contains_key(&binding) {
                return;
            }
            custom.0.insert(binding, Action::Spawn(COMMAND.to_string()));
            if let Err(why) = context.set("custom", custom) {
                eprintln!("clipit: cannot write shortcut: {why}");
            }
        }
        Err(why) => eprintln!("clipit: invalid shortcut binding: {why}"),
    }
}

/// D-Bus service: `dev.clipit.Clipit` / `/dev/clipit/Clipit`, method
/// `Toggle()` flips the popup. Used by `clipit --toggle`.
struct DbusToggle {
    sender: cosmic::iced::futures::channel::mpsc::Sender<Message>,
}

#[zbus::interface(name = "dev.clipit.Clipit")]
impl DbusToggle {
    async fn toggle(&self) {
        let mut sender = self.sender.clone();
        let _ = sender.send(Message::TogglePopup).await;
    }
}

fn dbus_service_stream() -> impl cosmic::iced::futures::Stream<Item = Message> {
    cosmic::iced::stream::channel(
        4,
        move |sender: cosmic::iced::futures::channel::mpsc::Sender<Message>| async move {
            let result: Result<(), zbus::Error> = async move {
                let builder = zbus::connection::Builder::session()?;
                let builder = builder.name("dev.clipit.Clipit")?;
                let builder = builder.serve_at(
                    "/dev/clipit/Clipit",
                    DbusToggle {
                        sender: sender.clone(),
                    },
                )?;
                let connection = builder.build().await?;
                let _ = connection;
                cosmic::iced::futures::future::pending::<()>().await;
                Ok(())
            }
            .await;
            if let Err(why) = result {
                eprintln!("clipit: dbus service error: {why}");
            }
        },
    )
}

fn expiry_stream() -> impl cosmic::iced::futures::Stream<Item = Message> {
    cosmic::iced::stream::channel(
        1,
        |mut sender: cosmic::iced::futures::channel::mpsc::Sender<Message>| async move {
            let mut ticker = tokio::time::interval(EXPIRY_INTERVAL);
            ticker.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);
            loop {
                ticker.tick().await;
                if sender.send(Message::ExpiryTick).await.is_err() {
                    break;
                }
            }
        },
    )
}

impl Default for App {
    fn default() -> Self {
        Self {
            core: cosmic::Core::default(),
            parked: None,
            draft: None,
            marked: Vec::new(),
            advancing: false,
            retry_queue: false,
            popup: None,
            config: Config::default(),
            history: History::default(),
            search: String::new(),
            search_id: TextInputId::unique(),
            last_set: None,
            expanded: None,
            expanded_html: false,
            selected: None,
            results: Vec::new(),
            current: 0,
            pending: None,
            retry: None,
            last_deleted: Vec::new(),
            show_settings: false,
            ignore_input: String::new(),
            export_msg: None,
            capture_paused: false,
            resume_at: None,
            conceal: false,
            capture_epoch: 0,
            retention_dirty: false,
            purge_armed: false,
            purge_msg: None,
        }
    }
}

impl cosmic::Application for App {
    type Executor = cosmic::executor::Default;
    type Flags = ();
    type Message = Message;
    const APP_ID: &'static str = APP_ID;

    fn core(&self) -> &cosmic::Core {
        &self.core
    }

    fn core_mut(&mut self) -> &mut cosmic::Core {
        &mut self.core
    }

    fn init(
        core: cosmic::Core,
        _flags: Self::Flags,
    ) -> (Self, Task<cosmic::Action<Self::Message>>) {
        // cosmic-config resolves absent keys from v3 before using defaults.
        let config =
            cosmic_config::Config::new(Self::APP_ID, Config::VERSION).map_or_default(|context| {
                match Config::get_entry(&context) {
                    Ok(config) => config,
                    Err((_errors, config)) => config,
                }
            });

        let mut history = History::load(&crate::history::data_dir());
        let retention_dirty = (history.apply_limits(config.expire_days, config.history_size)
            | history.image_limits(config.image_days, config.image_count))
            && !history.save(&[]);

        register_shortcut();

        (
            App {
                core,
                config,
                history,
                retention_dirty,
                ..Default::default()
            },
            Task::none(),
        )
    }

    fn on_close_requested(&self, id: Id) -> Option<Message> {
        Some(Message::PopupClosed(id))
    }

    fn view(&self) -> Element<'_, Self::Message> {
        self.core
            .applet
            .icon_button(if self.capture_paused {
                "media-playback-pause-symbolic"
            } else {
                "edit-paste-symbolic"
            })
            .on_press(Message::TogglePopup)
            .into()
    }

    fn view_window(&self, _id: Id) -> Element<'_, Self::Message> {
        if let Some(d) = &self.draft {
            self.editor(d)
        } else if self.show_settings {
            self.settings_view()
        } else {
            self.search_view()
        }
    }

    fn subscription(&self) -> Subscription<Self::Message> {
        let mut subs = vec![
            self.core
                .watch_config::<Config>(Self::APP_ID)
                .map(|update| Message::Config(update.config)),
            Subscription::run(dbus_service_stream),
        ];
        if !self.capture_paused {
            subs.push(
                clipboard::watch(
                    self.config.poll_ms,
                    self.config.capture_images,
                    self.config.capture_primary,
                    self.capture_epoch,
                )
                .map(|(epoch, clip)| Message::ClipboardContent(epoch, clip)),
            );
        }
        if self.config.expire_days != 0
            || self.config.image_days != 0
            || self.retention_dirty
            || self.resume_at.is_some()
            || self.parked.is_some()
        {
            subs.push(Subscription::run(expiry_stream));
        }

        // Keyboard navigation while the popup is open. Unlike
        // keyboard::listen(), listen_with() also sees keys the focused
        // search field consumed (arrow keys). Key events only reach this
        // process while one of its windows has focus, which is the popup.
        if self.popup.is_some() && (self.show_settings || self.draft.is_some()) {
            subs.push(listen_with(|event, _, _| match event {
                IcedEvent::Keyboard(KeyEvent::KeyPressed {
                    key: Key::Named(Named::Escape),
                    ..
                }) => Some(Message::Escape),
                _ => None,
            }));
        } else if self.popup.is_some() {
            subs.push(listen_with(|event, _status, _window| match event {
                IcedEvent::Keyboard(KeyEvent::KeyPressed {
                    key: Key::Character(c),
                    modifiers,
                    ..
                }) if modifiers.control() => match c.as_str() {
                    "z" => Some(Message::UndoDelete),
                    "e" => Some(Message::Edit),
                    "n" => Some(Message::NewSnippet),
                    "m" => Some(Message::Mark),
                    "p" => Some(Message::PinSelected),
                    _ => None,
                },
                IcedEvent::Keyboard(KeyEvent::KeyPressed {
                    key: Key::Named(name),
                    modifiers,
                    ..
                }) => match name {
                    Named::ArrowDown => Some(Message::NavDown),
                    Named::ArrowUp => Some(Message::NavUp),
                    Named::Enter => Some(Message::Activate(modifiers.shift())),
                    Named::Escape => Some(Message::Escape),
                    _ => None,
                },
                _ => None,
            }));
        }

        Subscription::batch(subs)
    }

    fn update(&mut self, message: Self::Message) -> Task<cosmic::Action<Self::Message>> {
        let refresh = matches!(
            message,
            Message::Search(_)
                | Message::ClipboardContent(..)
                | Message::ExpiryTick
                | Message::Delete(_)
                | Message::UndoDelete
                | Message::TogglePin(_)
                | Message::ToggleExpand(_)
                | Message::Config(_)
                | Message::Copied(_)
                | Message::ClearHistory
                | Message::ConfirmPurge
                | Message::Temporary
                | Message::SaveSnippet
                | Message::ShowSettings(false)
                | Message::Escape
                | Message::Clean(_)
        );
        let reveal = matches!(
            message,
            Message::NavUp
                | Message::NavDown
                | Message::Search(_)
                | Message::ClipboardContent(..)
                | Message::TogglePin(_)
                | Message::Delete(_)
        );
        match message {
            Message::Mark => {
                if let Some(id) = self.selected.clone() {
                    if let Some(i) = self.marked.iter().position(|x| x == &id) {
                        self.marked.remove(i);
                    } else {
                        self.marked.push(id);
                    }
                }
            }
            Message::Merge(sep) => {
                let entries = self
                    .marked
                    .iter()
                    .filter_map(|id| self.history.get(id))
                    .collect::<Vec<_>>();
                if entries.len() == self.marked.len()
                    && entries.iter().all(|e| e.kind == Kind::Text)
                    && entries
                        .iter()
                        .map(|e| e.text.len() + sep.len())
                        .sum::<usize>()
                        <= crate::history::MAX_ENTRY_BYTES
                {
                    self.draft = Some(Draft::new(
                        &entries
                            .iter()
                            .map(|e| e.text.as_str())
                            .collect::<Vec<_>>()
                            .join(sep),
                    ));
                }
            }
            Message::Next => {
                if self.pending.is_none()
                    && let Some(id) = self.marked.first().cloned()
                {
                    self.advancing = true;
                    return self.copy_entry(&id, false);
                }
            }
            Message::NewSnippet => self.draft = Some(Draft::new("")),
            Message::Edit => {
                if let Some(e) = self.selected.as_ref().and_then(|id| self.history.get(id))
                    && e.kind == Kind::Text
                {
                    let mut d = Draft::new(&e.text);
                    d.name.clone_from(&e.name);
                    d.tags.clone_from(&e.tags);
                    d.old = Some(e.id.clone());
                    self.draft = Some(d);
                }
            }
            Message::Escape if self.draft.is_some() => {
                self.draft = None;
            }
            Message::Input(a) => {
                if let Some(d) = &mut self.draft {
                    d.content.perform(a);
                    d.error = false;
                }
            }
            Message::Name(name) => {
                if let Some(d) = &mut self.draft {
                    d.name = name;
                }
            }
            Message::Tags(tags) => {
                if let Some(d) = &mut self.draft {
                    d.tags = tags;
                }
            }
            Message::Transform(a) => {
                if let Some(d) = &mut self.draft {
                    if let Some(out) = crate::actions::transform(a, &d.content.text())
                        .filter(|t| t.len() <= crate::history::MAX_ENTRY_BYTES)
                    {
                        d.content = widget::text_editor::Content::with_text(&out);
                        d.error = false;
                    } else {
                        d.error = true;
                    }
                }
            }
            Message::OpenLink => {
                if let Some(url) = self
                    .draft
                    .as_ref()
                    .and_then(|d| crate::actions::link(&d.content.text()))
                {
                    tokio::task::spawn_blocking(move || {
                        std::process::Command::new("xdg-open")
                            .arg(url.as_str())
                            .status()
                    });
                }
            }
            Message::SaveSnippet | Message::Export if self.parked.is_some() => {}
            Message::SaveSnippet => {
                if let Some(d) = &mut self.draft {
                    if self.history.writable()
                        && self.history.snippet(
                            d.old.as_deref(),
                            &d.name,
                            &d.tags,
                            d.content.text(),
                        )
                        && self.history.save(&self.last_deleted)
                    {
                        self.draft = None;
                        self.search = "is:snippet ".into();
                        self.selected = None;
                    } else {
                        d.error = true;
                    }
                }
            }
            Message::CopyDraft => {
                if let Some(d) = &mut self.draft
                    && self.pending.is_none()
                {
                    let text = d.content.text();
                    if text.is_empty() || text.len() > crate::history::MAX_ENTRY_BYTES {
                        d.error = true;
                        return Task::none();
                    }
                    self.pending = Some((String::new(), self.popup));
                    return Task::perform(
                        async move {
                            Message::Copied(
                                tokio::task::spawn_blocking(move || {
                                    let hash = clipboard::hash_text(&text);
                                    clipboard::set_clipboard(&Clip::Text { text, html: None })
                                        .then_some(hash)
                                })
                                .await
                                .ok()
                                .flatten(),
                            )
                        },
                        cosmic::Action::from,
                    );
                }
            }
            Message::TogglePopup => {
                self.draft = None;
                self.purge_armed = false;
                return if let Some(popup) = self.popup.take() {
                    destroy_popup(popup)
                } else {
                    let new_id = Id::unique();
                    self.popup.replace(new_id);
                    self.selected = None;
                    self.expanded = None;
                    self.expanded_html = false;
                    self.search.clear();
                    self.retry = None;
                    self.show_settings = false;
                    self.reconcile();
                    let mut popup_settings = self.core.applet.get_popup_settings(
                        self.core.main_window_id().unwrap(),
                        new_id,
                        None,
                        None,
                        None,
                    );
                    popup_settings.positioner.size_limits = Limits::NONE
                        .max_width(420.0)
                        .min_width(300.0)
                        .min_height(200.0)
                        .max_height(640.0);
                    Task::batch(vec![
                        get_popup(popup_settings),
                        text_input::focus::<Message>(self.search_id.clone())
                            .map(cosmic::Action::from),
                    ])
                };
            }
            Message::PopupClosed(id) => {
                if self.popup.as_ref() == Some(&id) {
                    self.popup = None;
                    self.draft = None;
                }
            }
            Message::Escape if self.show_settings => self.show_settings = false,
            Message::Escape if !self.search.is_empty() => {
                return self.update(Message::Search(String::new()));
            }
            Message::Escape => {
                self.purge_armed = false;
                if let Some(popup) = self.popup.take() {
                    return destroy_popup(popup);
                }
            }
            Message::Config(config) => {
                self.config = config;
                self.apply_retention();
            }
            Message::Picture(id, action) => {
                if let Some(popup) = self.popup
                    && let Some(e) = self.history.get(&id)
                    && let Some(path) =
                        crate::history::image_path(&crate::history::data_dir(), e.image.as_deref())
                {
                    return Task::perform(
                        async move {
                            Message::PictureReady(
                                popup,
                                id,
                                crate::picture::run(path, action).await,
                            )
                        },
                        cosmic::Action::from,
                    );
                }
            }
            Message::PictureReady(popup, id, result) => {
                if self.popup == Some(popup)
                    && self.expanded.as_ref() == Some(&id)
                    && self.history.get(&id).is_some()
                    && self.draft.is_none()
                    && !self.show_settings
                    && !self.conceal
                {
                    let mut d = Draft::new(result.as_deref().unwrap_or_default());
                    d.error = result.is_none();
                    self.draft = Some(d);
                }
            }
            Message::Temporary => {
                self.capture_epoch = self.capture_epoch.wrapping_add(1);
                self.last_deleted.clear();
                if self.pending.is_some() {
                    self.pending = Some((String::new(), None));
                }
                self.advancing = false;
                self.marked.clear();
                self.draft = None;
                self.last_set = None;
                self.search.clear();
                self.ignore_input.clear();
                self.selected = None;
                self.expanded = None;
                self.retry = None;
                self.purge_armed = false;
                self.export_msg = None;
                if let Some((saved, _)) = self.parked.take() {
                    self.history = saved;
                    self.apply_retention();
                } else {
                    self.parked = Some((
                        std::mem::take(&mut self.history),
                        std::time::Instant::now() + std::time::Duration::from_mins(15),
                    ));
                }
            }
            Message::Clean(recent) => {
                self.capture_epoch = self.capture_epoch.wrapping_add(1);
                self.history.clean(recent);
                self.last_deleted.clear();
                self.retention_dirty = !self.history.save(&[]);
            }
            Message::ImageDays => {
                self.config.image_days = if self.config.image_days >= 30 {
                    0
                } else {
                    cycle(&EXPIRE_PRESETS, self.config.image_days, 1)
                };
                self.write_config();
                self.apply_retention();
            }
            Message::ImageCount => {
                self.config.image_count = if self.config.image_count >= 500 {
                    0
                } else {
                    cycle(&[0, 10, 50, 100, 500], self.config.image_count, 1)
                };
                self.write_config();
                self.apply_retention();
            }
            Message::ExpiryTick => {
                if self
                    .parked
                    .as_ref()
                    .is_some_and(|(_, end)| std::time::Instant::now() >= *end)
                {
                    return self.update(Message::Temporary);
                }
                self.apply_retention();
                if self
                    .resume_at
                    .is_some_and(|t| t <= std::time::Instant::now())
                {
                    return self.update(Message::PauseCapture(false));
                }
            }
            Message::PauseFor(n) => {
                let task = self.update(Message::PauseCapture(true));
                self.resume_at =
                    Some(std::time::Instant::now() + std::time::Duration::from_secs(n * 60));
                return task;
            }
            Message::Conceal => self.conceal = !self.conceal,
            Message::PinSelected => {
                if let Some(id) = self.selected.clone() {
                    return self.update(Message::TogglePin(id));
                }
            }
            Message::PauseCapture(paused) => {
                self.resume_at = None;
                if self.capture_paused != paused {
                    self.capture_epoch = self.capture_epoch.wrapping_add(1);
                    self.capture_paused = paused;
                }
            }
            Message::ClipboardContent(epoch, _)
                if self.capture_paused || epoch != self.capture_epoch => {}
            Message::ClipboardContent(_, _)
                if self
                    .parked
                    .as_ref()
                    .is_some_and(|(_, deadline)| *deadline <= std::time::Instant::now()) =>
            {
                return self.update(Message::Temporary);
            }
            Message::ClipboardContent(_, content) => match content {
                Clip::Text { text, html } => {
                    let hash = clipboard::hash_text(&text);
                    if self.last_set == Some(hash) {
                        return Task::none();
                    }
                    if text.trim().is_empty() {
                        return Task::none();
                    }
                    if self
                        .history
                        .add_text(text, html, &self.config.ignore_patterns)
                    {
                        self.last_set = None;
                        self.history.prune(self.config.expire_days);
                        self.history.trim(self.config.history_size);
                        self.history
                            .image_limits(self.config.image_days, self.config.image_count);
                        self.retention_dirty = !self.history.save(&self.last_deleted);
                    }
                }
                Clip::Image { bytes, format } => {
                    if self.last_set == Some(clipboard::hash_bytes(&bytes)) {
                        return Task::none();
                    }
                    self.last_set = None;
                    let added = if self.parked.is_some() {
                        self.history.add_volatile_image(bytes)
                    } else {
                        self.history.add_image(&bytes, format.ext())
                    };
                    if added {
                        self.history.prune(self.config.expire_days);
                        self.history.trim(self.config.history_size);
                        self.history
                            .image_limits(self.config.image_days, self.config.image_count);
                        self.retention_dirty = !self.history.save(&self.last_deleted);
                    }
                }
            },
            Message::Copy(id) => return self.copy_entry(&id, false),
            Message::Retry => {
                if let Some((id, plain)) = self.retry.clone() {
                    self.advancing = self.retry_queue;
                    return self.copy_entry(&id, plain);
                }
            }
            Message::Copied(hash) => {
                if self
                    .pending
                    .as_ref()
                    .is_some_and(|(id, open)| id.is_empty() && *open == self.popup)
                {
                    if let Some(d) = &mut self.draft {
                        d.error = hash.is_none();
                    }
                    if hash.is_some() {
                        self.draft = None;
                    }
                }
                self.retry_queue = self.advancing && hash.is_none();
                if std::mem::take(&mut self.advancing)
                    && hash.is_some()
                    && self
                        .pending
                        .as_ref()
                        .is_some_and(|(id, _)| Some(id) == self.marked.first())
                {
                    self.marked.remove(0);
                }
                if let Some((id, popup)) = self.pending.take()
                    && let Some(hash) = hash
                {
                    self.last_set = Some(hash);
                    self.retry = None;
                    if let Some(entry) = self.history.get(&id).cloned() {
                        self.history.restore(entry);
                        self.retention_dirty = !self.history.save(&self.last_deleted);
                    }
                    if popup == self.popup
                        && let Some(open) = self.popup.take()
                    {
                        return destroy_popup(open);
                    }
                }
            }
            Message::Delete(id) => {
                if let Some(removed) = self.history.delete(&id) {
                    self.last_deleted.push(removed);
                    if self.last_deleted.len() > 20 {
                        self.last_deleted.remove(0);
                    }
                    self.retention_dirty = !self.history.save(&self.last_deleted);
                }
                if self.expanded.as_deref() == Some(&id) {
                    self.expanded = None;
                }
            }
            Message::UndoDelete => {
                self.apply_retention();
                if let Some(entry) = self.last_deleted.pop() {
                    self.history.restore(entry);
                    self.history.trim(self.config.history_size);
                    self.history
                        .image_limits(self.config.image_days, self.config.image_count);
                    self.retention_dirty = !self.history.save(&self.last_deleted);
                }
            }
            Message::TogglePin(id) => {
                self.history.toggle_pin(&id);
                self.retention_dirty = !self.history.save(&self.last_deleted);
            }
            Message::ToggleExpand(id) => {
                self.selected = Some(id.clone());
                self.expanded = if self.expanded.as_deref() == Some(id.as_str()) {
                    None
                } else {
                    Some(id)
                };
                self.expanded_html = false;
            }
            Message::ToggleHtmlView => {
                self.expanded_html = !self.expanded_html;
            }
            Message::TogglePrimary(enabled) => {
                self.config.capture_primary = enabled;
                self.write_config();
            }
            Message::ClearHistory => {
                self.capture_epoch = self.capture_epoch.wrapping_add(1);
                self.history.clear();
                self.last_deleted.clear();
                self.retention_dirty = !self.history.save(&[]);
            }
            Message::ArmPurge => {
                self.purge_armed = true;
                self.purge_msg = None;
            }
            Message::CancelPurge => self.purge_armed = false,
            Message::ConfirmPurge => {
                if self.purge_armed {
                    self.purge_armed = false;
                    self.capture_epoch = self.capture_epoch.wrapping_add(1);
                    self.purge_msg = Some(match self.history.purge(&mut self.last_deleted) {
                        Ok(()) => {
                            self.retention_dirty = false;
                            fl!("purged-history")
                        }
                        Err(why) => fl!("purge-history-failed", error = why.to_string()),
                    });
                    self.expanded = None;
                    self.selected = None;
                }
            }
            Message::Search(search) => {
                self.search = search;
                self.selected = None;
                self.expanded = None;
                self.retry = None;
            }
            Message::NavUp | Message::NavDown if !self.show_settings => {
                let i = self.current;
                let next = if matches!(message, Message::NavDown) {
                    i + 1
                } else {
                    i.saturating_sub(1)
                };
                if let Some(e) = self.results.get(next).and_then(|&i| self.history.at(i)) {
                    self.current = next;
                    self.selected = Some(e.id.clone());
                    self.expanded = None;
                }
            }
            Message::Activate(plain) if !self.show_settings => {
                if let Some(id) = self.selected.clone() {
                    return self.copy_entry(&id, plain);
                }
            }
            Message::Activate(_) | Message::NavUp | Message::NavDown => {}
            Message::ShowSettings(show) => {
                self.purge_armed = false;
                self.show_settings = show;
                self.export_msg = None;
            }
            Message::HistorySize(direction) => {
                let next = cycle(&SIZE_PRESETS, self.config.history_size, direction);
                if next != self.config.history_size {
                    self.config.history_size = next;
                    self.write_config();
                    self.history.trim(next);
                    self.retention_dirty = !self.history.save(&self.last_deleted);
                }
            }
            Message::PollRate(direction) => {
                let next = cycle(&POLL_PRESETS, self.config.poll_ms, direction);
                if next != self.config.poll_ms {
                    self.config.poll_ms = next;
                    self.write_config();
                }
            }
            Message::ExpireDays(direction) => {
                let next = cycle(&EXPIRE_PRESETS, self.config.expire_days, direction);
                if next != self.config.expire_days {
                    self.config.expire_days = next;
                    self.write_config();
                    self.apply_retention();
                }
            }
            Message::ToggleImages(enabled) => {
                self.config.capture_images = enabled;
                self.write_config();
            }
            Message::IgnoreInput(input) => self.ignore_input = input,
            Message::IgnoreAdd => {
                let pattern = self.ignore_input.trim().to_string();
                if !pattern.is_empty() && !self.config.ignore_patterns.contains(&pattern) {
                    self.config.ignore_patterns.push(pattern);
                    self.write_config();
                }
                self.ignore_input.clear();
            }
            Message::IgnoreRemove(pattern) => {
                self.config.ignore_patterns.retain(|p| p != &pattern);
                self.write_config();
            }
            Message::Export => {
                self.export_msg = Some(export_history(&self.history));
            }
        }
        if refresh {
            let live = |id: &String| self.history.get(id).is_some();
            self.marked.retain(live);
            if self.retry.as_ref().is_some_and(|(id, _)| !live(id)) {
                self.retry = None;
            }
        }
        if self.popup.is_some() && !self.show_settings {
            if refresh {
                self.reconcile();
            }
            if reveal && self.expanded.is_none() {
                use cosmic::iced::widget::operation::{AbsoluteOffset, scroll_to};
                let i = self.current.saturating_sub(self.start());
                return scroll_to(
                    TextInputId::new("results"),
                    AbsoluteOffset {
                        x: 0.,
                        y: f32::from(u16::try_from(i.saturating_sub(2)).unwrap_or_default()) * 72.,
                    },
                );
            }
        }
        Task::none()
    }

    fn style(&self) -> Option<cosmic::iced::theme::Style> {
        Some(cosmic::applet::style())
    }
}

/// Writes a timestamped export folder with history.json and all image files.
fn export_history(history: &History) -> String {
    let base = if let Some(dir) = std::env::var_os("XDG_DOCUMENTS_DIR") {
        std::path::PathBuf::from(dir)
    } else {
        let home = std::path::PathBuf::from(std::env::var_os("HOME").unwrap_or_default());
        let docs = home.join("Documents");
        if docs.is_dir() { docs } else { home }
    };
    let ts = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_or(0, |d| d.as_secs());
    let dir = base.join(format!("clipit-export-{ts}"));
    if let Err(why) = ensure_private_dir(&dir.join("images")) {
        return fl!("export-failed", error = why.to_string());
    }
    let entries = history.display();
    for entry in &entries {
        if let Some(file) = &entry.image
            && let Some(src) = crate::history::image_path(&crate::history::data_dir(), Some(file))
            && let Ok(bytes) = std::fs::read(src)
        {
            let _ = write_private(&dir.join("images").join(file), &bytes);
        }
    }
    match serde_json::to_string_pretty(&entries) {
        Ok(json) => match write_private(&dir.join("history.json"), json.as_bytes()) {
            Ok(()) => fl!("exported-to", path = dir.display().to_string()),
            Err(why) => fl!("export-failed", error = why.to_string()),
        },
        Err(why) => fl!("export-failed", error = why.to_string()),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use cosmic::Application;
    #[test]
    fn search_and_failure_preserve_identity() {
        let mut a = App {
            popup: Some(Id::unique()),
            ..App::default()
        };
        for t in ["dummy a", "dummy b"] {
            a.history.add_text(t.into(), None, &[]);
        }
        let _ = a.update(Message::Search("dummy".into()));
        let first = a.selected.clone().unwrap();
        assert_eq!(a.history.get(&first).unwrap().text, "dummy b");
        let _ = a.update(Message::NavDown);
        let second = a.selected.clone().unwrap();
        assert_ne!(first, second);
        a.history.add_text("dummy c".into(), None, &[]);
        a.reconcile();
        assert_eq!(a.selected.as_ref(), Some(&second));
        a.pending = Some((second.clone(), a.popup));
        a.retry = Some((second.clone(), false));
        let _ = a.update(Message::Copied(None));
        assert!(a.popup.is_some() && a.retry.is_some());
        assert_eq!(a.visible()[0].text, "dummy c");
        assert_eq!(a.selected, Some(second));
    }

    #[test]
    fn temporary_drops_every_buffer_and_stale_events() {
        let mut a = App::default();
        a.history.add_text("regular".into(), None, &[]);
        let _ = a.update(Message::Temporary);
        assert_eq!(a.history.total(), 0);
        let input = |epoch| {
            Message::ClipboardContent(
                epoch,
                Clip::Text {
                    text: "dummy secret".into(),
                    html: None,
                },
            )
        };
        let _ = a.update(input(0));
        assert_eq!(a.history.total(), 0);
        let _ = a.update(input(a.capture_epoch));
        assert_eq!(a.history.total(), 1);
        let _ = a.update(Message::ClipboardContent(
            a.capture_epoch,
            Clip::Image {
                bytes: vec![1, 2],
                format: clipboard::ImageFormat::Png,
            },
        ));
        assert_eq!(a.history.usage().1, 2);
        let _ = a.update(Message::Export);
        assert!(a.export_msg.is_none());
        a.draft = Some(Draft::new("dummy draft"));
        a.parked.as_mut().unwrap().1 = std::time::Instant::now();
        let _ = a.update(Message::ExpiryTick);
        assert!(a.draft.is_none());
        assert_eq!(a.history.display()[0].text, "regular");
        let _ = a.update(Message::PauseFor(5));
        let stale = a.capture_epoch;
        a.resume_at = Some(std::time::Instant::now());
        let _ = a.update(Message::ExpiryTick);
        assert!(!a.capture_paused);
        let _ = a.update(input(stale));
        assert_eq!(a.history.total(), 1);
    }
    #[test]
    fn navigate_past_render_limit_and_merge_in_mark_order() {
        let mut a = App {
            popup: Some(Id::unique()),
            ..App::default()
        };
        for n in 0..300 {
            a.history.add_text(format!("dummy {n}"), None, &[]);
        }
        a.reconcile();
        let _ = a.update(Message::Mark);
        for _ in 0..250 {
            let _ = a.update(Message::NavDown);
        }
        assert_eq!(a.current, 250);
        assert!(
            a.visible()
                .iter()
                .any(|e| Some(&e.id) == a.selected.as_ref())
        );
        let _ = a.update(Message::Mark);
        let _ = a.update(Message::Merge(", "));
        assert_eq!(
            a.draft.as_ref().unwrap().content.text(),
            "dummy 299, dummy 49"
        );
        let _ = a.update(Message::Escape);
        let id = a.marked[0].clone();
        a.pending = Some((id.clone(), a.popup));
        a.advancing = true;
        let _ = a.update(Message::Copied(None));
        assert_eq!(a.marked.len(), 2);
        a.pending = Some((id, a.popup));
        a.advancing = true;
        let _ = a.update(Message::Copied(Some(1)));
        assert_eq!(a.marked.len(), 1);
        assert!(a.popup.is_none());
    }
}
