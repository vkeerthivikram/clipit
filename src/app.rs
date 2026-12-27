mod export;
mod update;
mod view;

use cosmic::Element;
use cosmic::cosmic_config::{self, CosmicConfigEntry, cosmic_config_derive::CosmicConfigEntry};
use cosmic::iced::Subscription;
use cosmic::iced::core::widget::Id as TextInputId;
use cosmic::iced::event::{Event as IcedEvent, listen_with};
use cosmic::iced::futures::SinkExt;
use cosmic::iced::keyboard::{Event as KeyEvent, Key, key::Named};
use cosmic::iced::{Task, window::Id};
use cosmic::widget;
use std::io::Read;
use std::time::Instant;

use crate::clipboard::{self, Clip};
use crate::history::{Entry, History, Kind};
use export::export_history;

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

impl Config {
    fn enforce_limits(&self, history: &mut History) -> bool {
        history.apply_limits(
            self.expire_days,
            self.history_size,
            self.image_days,
            self.image_count,
        )
    }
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
    PictureReady(u64, Id, String, Option<String>),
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
    CapturedEnter(bool),
    SearchActivated(Id, String, bool),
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

#[derive(Default)]
struct Settings {
    open: bool,
    ignore_input: String,
    export_msg: Option<String>,
    purge_armed: bool,
    purge_msg: Option<String>,
}

#[derive(Default, Clone, Copy)]
enum Capture {
    #[default]
    Running,
    Paused,
    Until(Instant),
}

impl Capture {
    fn paused(self) -> bool {
        !matches!(self, Self::Running)
    }
}

#[derive(Default, PartialEq, Eq)]
enum QueueCopy {
    #[default]
    Idle,
    Pending,
    Retry,
    PreviousSession,
}

pub struct App {
    parked: Option<(History, std::time::Instant)>,
    draft: Option<Draft>,
    marked: Vec<String>,
    queue_copy: QueueCopy,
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
    undo_error: Option<crate::history::UndoError>,
    settings: Settings,
    capture: Capture,
    conceal: bool,
    capture_epoch: u64,
    picture_epoch: u64,
    /// Only a successful write to the persistent store can clear this flag.
    retention_dirty: bool,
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

    fn save_history(&mut self) {
        if self.parked.is_none() {
            self.retention_dirty = !self.history.save(&self.last_deleted);
        }
    }

    fn apply_retention(&mut self) {
        // The regular store still has its own expiry clock during a temporary session.
        if let Some((regular, _)) = &mut self.parked
            && (self.config.enforce_limits(regular) || self.retention_dirty)
        {
            self.retention_dirty = !regular.save(&[]);
        }
        let changed = self.config.enforce_limits(&mut self.history);
        let undo_expired = History::prune_undo(&mut self.last_deleted, self.config.expire_days);
        let image_expired =
            History::prune_image_undo(&mut self.last_deleted, self.config.image_days);
        if undo_expired || image_expired {
            self.undo_error = None;
        }
        if changed || undo_expired || image_expired || self.retention_dirty {
            self.save_history();
        }
    }

    fn copy_entry(&mut self, id: &str, plain: bool, queued: bool) -> Task<cosmic::Action<Message>> {
        let Some(entry) = self.history.get(id) else {
            return Task::none();
        };
        if self.pending.is_some() {
            return Task::none();
        }
        self.picture_epoch = self.picture_epoch.wrapping_add(1);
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
                            let clip = clipboard::checked_image(bytes)?;
                            clipboard::set_clipboard(&clip).then_some(hash)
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
        self.queue_copy = if queued {
            QueueCopy::Pending
        } else {
            QueueCopy::Idle
        };
        self.pending = Some((id.to_owned(), self.popup));
        Task::perform(
            async move { Message::Copied(task.await.ok().flatten()) },
            cosmic::Action::from,
        )
    }
    fn refresh_results(&mut self, refresh: bool, reveal: bool) -> Task<cosmic::Action<Message>> {
        if refresh {
            if self.last_deleted.is_empty() {
                self.undo_error = None;
            }
            let live = |id: &String| self.history.get(id).is_some();
            self.marked.retain(live);
            if self.expanded.as_ref().is_some_and(|id| !live(id)) {
                self.expanded = None;
                self.picture_epoch = self.picture_epoch.wrapping_add(1);
            }
            if self.retry.as_ref().is_some_and(|(id, _)| !live(id)) {
                self.retry = None;
            }
        }
        if self.popup.is_some() && !self.settings.open {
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
            queue_copy: QueueCopy::Idle,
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
            undo_error: None,
            settings: Settings::default(),
            capture: Capture::Running,
            conceal: false,
            capture_epoch: 0,
            picture_epoch: 0,
            retention_dirty: false,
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
        let retention_dirty = config.enforce_limits(&mut history) && !history.save(&[]);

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
            .icon_button(if self.capture.paused() {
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
        } else if self.settings.open {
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
        if !self.capture.paused() {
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
            || matches!(self.capture, Capture::Until(_))
            || self.parked.is_some()
        {
            subs.push(Subscription::run(expiry_stream));
        }

        // Keyboard navigation while the popup is open. Unlike
        // keyboard::listen(), listen_with() also sees keys the focused
        // search field consumed (arrow keys). Key events only reach this
        // process while one of its windows has focus, which is the popup.
        if self.popup.is_some() && (self.settings.open || self.draft.is_some()) {
            subs.push(listen_with(|event, _, _| match event {
                IcedEvent::Keyboard(KeyEvent::KeyPressed {
                    key: Key::Named(Named::Escape),
                    ..
                }) => Some(Message::Escape),
                _ => None,
            }));
        } else if self.popup.is_some() {
            subs.push(listen_with(|event, status, _window| match event {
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
                    Named::Enter if status == cosmic::iced::event::Status::Captured => {
                        Some(Message::CapturedEnter(modifiers.shift()))
                    }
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
                | Message::PinSelected
                | Message::Clean(_)
        );
        let clearing_search = matches!(message, Message::Escape)
            && self.draft.is_none()
            && !self.settings.open
            && !self.search.is_empty();
        let reveal = clearing_search
            || matches!(
                message,
                Message::NavUp
                    | Message::NavDown
                    | Message::Search(_)
                    | Message::TogglePin(_)
                    | Message::PinSelected
                    | Message::Delete(_)
            );
        let refocus = matches!(
            message,
            Message::Escape | Message::ShowSettings(false) | Message::SaveSnippet
        );
        let mut task = self.dispatch(message);
        if refresh || reveal {
            task = Task::batch([task, self.refresh_results(refresh, reveal)]);
        }
        if refocus && self.popup.is_some() && !self.settings.open && self.draft.is_none() {
            let focus = widget::text_input::focus::<Message>(self.search_id.clone())
                .map(cosmic::Action::from);
            return Task::batch([task, focus]);
        }
        task
    }

    fn style(&self) -> Option<cosmic::iced::theme::Style> {
        Some(cosmic::applet::style())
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
        assert!(a.settings.export_msg.is_none());
        a.draft = Some(Draft::new("dummy draft"));
        a.parked.as_mut().unwrap().1 = std::time::Instant::now();
        let _ = a.update(Message::ExpiryTick);
        assert!(a.draft.is_none());
        assert_eq!(a.history.display()[0].text, "regular");
        let _ = a.update(Message::PauseFor(5));
        let stale = a.capture_epoch;
        a.capture = Capture::Until(Instant::now());
        let _ = a.update(Message::ExpiryTick);
        assert!(!a.capture.paused());
        let _ = a.update(input(stale));
        assert_eq!(a.history.total(), 1);
    }
    #[test]
    fn ignored_captures_leave_the_scrolled_popup_alone() {
        let mut app = App {
            popup: Some(Id::unique()),
            ..App::default()
        };
        app.config.ignore_patterns.push("ignore".into());
        app.last_set = Some(clipboard::hash_text("self copy"));
        for text in ["   ", "self copy", "ignore me"] {
            let task = app.update(Message::ClipboardContent(
                0,
                Clip::Text {
                    text: text.into(),
                    html: None,
                },
            ));
            assert_eq!(task.units(), 0);
        }
        assert_eq!(app.history.total(), 0);
    }

    #[test]
    fn escape_clears_a_scrolled_query_and_reveals_the_first_row() {
        let mut app = App {
            popup: Some(Id::unique()),
            ..App::default()
        };
        for i in 0..20 {
            app.history.add_text(format!("match {i}"), None, &[]);
        }
        app.history.add_text("first".into(), None, &[]);
        let _ = app.update(Message::Search("match".into()));
        for _ in 0..10 {
            let _ = app.update(Message::NavDown);
        }
        assert_eq!(app.current, 10);
        let task = app.update(Message::Escape);
        assert!(task.units() > 0);
        assert_eq!(app.search, "");
        assert!(app.popup.is_some());
        assert_eq!(app.current, 0);
        assert_eq!(
            app.history
                .get(app.selected.as_ref().unwrap())
                .unwrap()
                .text,
            "first"
        );
    }

    #[test]
    fn merge_counts_bytes_and_only_separators_between_entries() {
        use crate::history::MAX_ENTRY_BYTES;
        for separator in ["\n", ", ", " · "] {
            for total in [MAX_ENTRY_BYTES - 1, MAX_ENTRY_BYTES, MAX_ENTRY_BYTES + 1] {
                let mut app = App::default();
                let first = "é".repeat(25_000);
                let second = "b".repeat(total - first.len() - separator.len());
                for text in [&first, &second] {
                    assert!(app.history.add_text(text.clone(), None, &[]));
                    app.marked.push(app.history.display()[0].id.clone());
                }
                let _ = app.update(Message::Merge(separator));
                let actual = app.draft.map(|d| d.content.text());
                assert_eq!(
                    actual,
                    (total <= MAX_ENTRY_BYTES).then(|| format!("{first}{separator}{second}"))
                );
            }
        }
    }

    #[test]
    fn temporary_edits_cannot_cancel_a_persistent_clear_retry() {
        for retry_in_temporary in [false, true] {
            let dir = crate::history::test_support::TestDir::new();
            let mut app = App {
                history: History::load(&dir.0),
                ..App::default()
            };
            let text = |s: &str| Clip::Text {
                text: s.into(),
                html: None,
            };
            let _ = app.update(Message::ClipboardContent(0, text("remove me")));
            let blocked = dir.0.join("history.json.tmp");
            std::fs::create_dir(&blocked).unwrap();
            let _ = app.update(Message::ClearHistory);
            assert!(app.retention_dirty);
            let _ = app.update(Message::Temporary);
            let _ = app.update(Message::ClipboardContent(
                app.capture_epoch,
                text("temporary"),
            ));
            assert!(app.retention_dirty);
            std::fs::remove_dir(blocked).unwrap();
            if retry_in_temporary {
                let _ = app.update(Message::ExpiryTick);
                assert_eq!(app.history.total(), 1);
                assert!(!app.retention_dirty);
                assert_eq!(std::fs::read(dir.0.join("history.json")).unwrap(), b"[]");
            }
            let _ = app.update(Message::Temporary);
            assert!(!app.retention_dirty);
            drop(app);
            assert_eq!(History::load(&dir.0).total(), 0);
        }
    }

    #[test]
    fn failed_snippet_save_keeps_draft_and_allows_retry_after_another_capture() {
        let dir = crate::history::test_support::TestDir::new();
        let mut app = App {
            history: History::load(&dir.0),
            draft: Some(Draft::new("draft text")),
            ..App::default()
        };
        let _ = app.update(Message::Name("unique".into()));
        let blocked = dir.0.join("history.json.tmp");
        std::fs::create_dir(&blocked).unwrap();
        let _ = app.update(Message::SaveSnippet);
        let draft = app.draft.as_ref().unwrap();
        assert!(draft.error);
        assert_eq!(draft.content.text(), "draft text");
        std::fs::remove_dir(blocked).unwrap();
        let _ = app.update(Message::ClipboardContent(
            app.capture_epoch,
            Clip::Text {
                text: "unrelated".into(),
                html: None,
            },
        ));
        assert_eq!(app.history.total(), 1);
        let snapshot = std::fs::read_to_string(dir.0.join("history.json")).unwrap();
        assert!(!snapshot.contains("draft text"));
        let _ = app.update(Message::SaveSnippet);
        assert!(app.draft.is_none());
        drop(app);
        let history = History::load(&dir.0);
        assert_eq!(history.total(), 2);
        assert_eq!(history.display()[0].text, "draft text");
    }

    #[test]
    fn undo_collision_is_visible_and_does_not_overwrite_the_new_snippet() {
        let dir = crate::history::test_support::TestDir::new();
        let mut app = App {
            history: History::load(&dir.0),
            ..App::default()
        };
        for text in ["original", "replacement"] {
            app.draft = Some(Draft::new(text));
            let _ = app.update(Message::Name("same name".into()));
            let _ = app.update(Message::SaveSnippet);
            assert!(app.draft.is_none());
            if text == "original" {
                let _ = app.update(Message::Delete(app.history.display()[0].id.clone()));
            }
        }
        let _ = app.update(Message::UndoDelete);
        assert!(matches!(
            app.undo_error,
            Some(crate::history::UndoError::SnippetConflict)
        ));
        assert_eq!(app.last_deleted[0].text, "original");
        drop(app);
        assert_eq!(History::load(&dir.0).display()[0].text, "replacement");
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
        a.queue_copy = QueueCopy::Pending;
        let _ = a.update(Message::Copied(None));
        assert_eq!(a.marked.len(), 2);
        a.pending = Some((id, a.popup));
        a.queue_copy = QueueCopy::Pending;
        let _ = a.update(Message::Copied(Some(1)));
        assert_eq!(a.marked.len(), 1);
        assert!(a.popup.is_none());
    }

    #[test]
    fn late_copy_result_cannot_dismiss_a_changed_draft_or_replacement() {
        for result in [None, Some(42)] {
            for edit in [
                Message::Name("edited".into()),
                Message::Transform("Aa→AA"),
                Message::Escape,
            ] {
                let mut app = App {
                    popup: Some(Id::unique()),
                    draft: Some(Draft::new("draft")),
                    ..App::default()
                };
                let _ = app.update(Message::CopyDraft);
                assert!(app.pending.is_some());
                let _ = app.update(edit);
                if app.draft.is_none() {
                    let _ = app.update(Message::NewSnippet);
                    let _ = app.update(Message::Name("replacement".into()));
                }
                let _ = app.update(Message::Copied(result));
                assert!(app.popup.is_some());
                assert!(!app.draft.as_ref().unwrap().error);
                assert!(app.pending.is_none());
            }
        }
    }

    #[test]
    fn a_draft_failure_keeps_the_queue_retry() {
        let mut app = App {
            popup: Some(Id::unique()),
            ..App::default()
        };
        assert!(app.history.add_text("first".into(), None, &[]));
        let id = app.history.at(0).unwrap().id.clone();
        app.marked.push(id.clone());
        app.pending = Some((id.clone(), app.popup));
        app.retry = Some((id.clone(), false));
        app.queue_copy = QueueCopy::Pending;
        let _ = app.update(Message::Copied(None));
        app.draft = Some(Draft::new("unrelated"));
        let _ = app.update(Message::CopyDraft);
        let _ = app.update(Message::Copied(None));
        let _ = app.update(Message::Escape);
        assert_eq!(app.retry, Some((id, false)));
        assert!(app.queue_copy == QueueCopy::Retry);
    }

    #[test]
    fn newer_picture_action_and_session_supersede_the_old_result() {
        let dir = crate::history::test_support::TestDir::new();
        let popup = Id::unique();
        let mut app = App {
            popup: Some(popup),
            history: History::load(&dir.0),
            ..App::default()
        };
        assert!(app.history.add_image(b"dummy", "png"));
        let id = app.history.at(0).unwrap().id.clone();
        let _ = app.update(Message::ToggleExpand(id.clone()));
        // Don't execute the workers. Deliver their completions in a chosen order.
        let _ = app.update(Message::Picture(id.clone(), "OCR"));
        let first = app.picture_epoch;
        let _ = app.update(Message::Picture(id.clone(), "QR"));
        let second = app.picture_epoch;
        let deliver =
            |epoch| Message::PictureReady(epoch, popup, id.clone(), Some("dummy result".into()));
        let _ = app.update(deliver(first));
        assert!(app.draft.is_none());
        let _ = app.update(deliver(second));
        assert_eq!(app.draft.as_ref().unwrap().content.text(), "dummy result");
        let _ = app.update(Message::Escape);
        let _ = app.update(Message::Picture(id.clone(), "HEX"));
        let third = app.picture_epoch;
        let _ = app.update(Message::Temporary);
        let _ = app.update(Message::Temporary);
        let _ = app.update(Message::ToggleExpand(id.clone()));
        let _ = app.update(deliver(third));
        assert!(app.draft.is_none());
    }

    #[test]
    fn discard_undo_reclaims_the_image_and_regular_expiry_runs_while_parked() {
        use crate::history::{image_path, test_support::TestDir, write_private};
        let dir = TestDir::new();
        let path = dir.0.join("history.json");
        write_private(
            &path,
            br#"[{"text":"expired","kind":"text","pinned":false,"ts":1}]"#,
        )
        .unwrap();
        let mut app = App {
            history: History::load(&dir.0),
            ..App::default()
        };
        assert!(app.history.add_image(b"dummy", "png"));
        let entry = app.history.at(0).unwrap();
        let file = image_path(&dir.0, entry.image.as_deref()).unwrap();
        let id = entry.id.clone();
        let _ = app.update(Message::Delete(id));
        assert!(file.is_file());
        let _ = app.update(Message::Temporary);
        assert!(!file.exists());
        assert!(app.history.add_text("temporary".into(), None, &[]));
        app.config.expire_days = 1;
        let _ = app.update(Message::ExpiryTick);
        assert_eq!(app.history.total(), 1);
        assert_eq!(std::fs::read(path).unwrap(), b"[]");
    }

    #[test]
    fn conceal_releases_expansion_and_unpin_enforces_the_limit() {
        let mut app = App {
            popup: Some(Id::unique()),
            ..App::default()
        };
        app.config.history_size = 50;
        for i in 0..50 {
            assert!(app.history.add_text(i.to_string(), None, &[]));
        }
        let id = app.history.at(45).unwrap().id.clone();
        let _ = app.update(Message::ToggleExpand(id.clone()));
        let _ = app.update(Message::Conceal);
        let _ = app.update(Message::ToggleExpand(id.clone()));
        assert!(app.expanded.is_none());
        assert!(app.update(Message::PinSelected).units() > 0);
        assert_eq!(app.current, 0);
        assert!(app.history.add_text("another".into(), None, &[]));
        let _ = app.update(Message::TogglePin(id));
        assert_eq!(app.history.total(), 50);
        assert_eq!(app.history.pinned_count(), 0);
    }

    #[test]
    fn delayed_search_enter_does_not_copy_a_changed_selection() {
        let popup = Id::unique();
        let mut app = App {
            popup: Some(popup),
            ..App::default()
        };
        for item in ["one", "two"] {
            assert!(app.history.add_text(item.into(), None, &[]));
        }
        app.reconcile();
        let old = app.selected.clone().unwrap();
        let _ = app.update(Message::NavDown);
        let _ = app.update(Message::SearchActivated(popup, old, false));
        assert!(app.pending.is_none());
        let current = app.selected.clone().unwrap();
        let _ = app.update(Message::SearchActivated(
            Id::unique(),
            current.clone(),
            true,
        ));
        assert!(app.pending.is_none());
        let _ = app.update(Message::NewSnippet);
        let _ = app.update(Message::SearchActivated(popup, current, false));
        assert!(app.pending.is_none());
        assert!(app.update(Message::Escape).units() > 0);
    }

    #[test]
    fn review_capture_flags_invalidate_pending_events() {
        let mut app = App::default();
        let _ = app.update(Message::Temporary);
        app.config.capture_primary = true;
        let old = app.capture_epoch;
        let mut config = app.config.clone();
        config.capture_primary = false;
        let _ = app.update(Message::Config(config));
        let _ = app.update(Message::ClipboardContent(
            old,
            Clip::Text {
                text: "stale primary".into(),
                html: None,
            },
        ));
        assert_eq!(app.history.total(), 0);
        let previous = app.capture_epoch;
        let mut config = app.config.clone();
        config.capture_images = false;
        let _ = app.update(Message::Config(config));
        let _ = app.update(Message::ClipboardContent(
            previous,
            Clip::Image {
                bytes: vec![1, 2],
                format: clipboard::ImageFormat::Png,
            },
        ));
        assert_eq!(app.history.total(), 0);
        let _ = app.update(Message::ClipboardContent(
            app.capture_epoch,
            Clip::Text {
                text: "fresh".into(),
                html: None,
            },
        ));
        assert_eq!(app.history.total(), 1);
    }

    #[test]
    fn review_old_session_copy_cannot_mask_new_external_content() {
        let mut app = App {
            popup: Some(Id::unique()),
            ..App::default()
        };
        let _ = app.update(Message::Temporary);
        app.draft = Some(Draft::new("X"));
        let _ = app.update(Message::CopyDraft);
        assert!(app.pending.is_some());
        let _ = app.update(Message::Temporary);
        let capture = |epoch, s: &str| {
            Message::ClipboardContent(
                epoch,
                Clip::Text {
                    text: s.into(),
                    html: None,
                },
            )
        };
        let _ = app.update(capture(app.capture_epoch, "Y"));
        let _ = app.update(Message::Copied(Some(clipboard::hash_text("X"))));
        assert!(app.pending.is_none());
        let _ = app.update(capture(app.capture_epoch, "X"));
        assert_eq!(app.history.total(), 2);
    }

    #[test]
    fn review_image_limit_precedes_total_limit() {
        let mut app = App::default();
        let _ = app.update(Message::Temporary);
        app.config.history_size = 2;
        app.config.image_count = 1;
        assert!(app.history.add_text("keep".into(), None, &[]));
        for n in [1, 2] {
            let _ = app.update(Message::ClipboardContent(
                app.capture_epoch,
                Clip::Image {
                    bytes: vec![n],
                    format: clipboard::ImageFormat::Png,
                },
            ));
        }
        assert_eq!(app.history.total(), 2);
        assert_eq!(app.history.at(1).unwrap().text, "keep");
    }
}
