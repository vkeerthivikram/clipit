use super::{
    App, Capture, Draft, EXPIRE_PRESETS, Message, POLL_PRESETS, QueueCopy, SIZE_PRESETS, cycle,
    export_history,
};
use crate::clipboard::{self, Clip};
use crate::fl;
use crate::history::Kind;
use cosmic::iced::platform_specific::shell::wayland::commands::popup::{destroy_popup, get_popup};
use cosmic::iced::{Limits, Task, window::Id};
use cosmic::widget::{self, text_input};
use std::time::{Duration, Instant};

type AppTask = Task<cosmic::Action<Message>>;

impl App {
    // A copy can still succeed after an edit or a change of view. It must not
    // close the newer editor or assign its failure to the new draft.
    fn invalidate_editor_tasks(&mut self, message: &Message) {
        if matches!(
            message,
            Message::NewSnippet
                | Message::Edit
                | Message::Merge(_)
                | Message::Name(_)
                | Message::Tags(_)
                | Message::Transform(_)
                | Message::SaveSnippet
                | Message::Search(_)
                | Message::Escape
                | Message::ShowSettings(_)
                | Message::ToggleExpand(_)
                | Message::Conceal
                | Message::Picture(_, _)
                | Message::NavUp
                | Message::NavDown
                | Message::TogglePopup
        ) || matches!(message, Message::Input(action) if action.is_edit())
        {
            if let Some((_, popup)) = &mut self.pending {
                *popup = None;
            }
            self.picture_epoch = self.picture_epoch.wrapping_add(1);
        }
    }

    pub(super) fn dispatch(&mut self, message: Message) -> AppTask {
        self.invalidate_editor_tasks(&message);
        match message {
            Message::Mark => self.toggle_mark(),
            Message::Merge(separator) => self.merge_marked(separator),
            Message::Next => return self.copy_next(),
            Message::NewSnippet => self.draft = Some(Draft::new("")),
            Message::Edit => self.edit_selected(),
            Message::Escape => return self.escape(),
            Message::Input(action) => self.edit_input(action),
            Message::Name(name) => {
                if let Some(draft) = &mut self.draft {
                    draft.name = name;
                }
            }
            Message::Tags(tags) => {
                if let Some(draft) = &mut self.draft {
                    draft.tags = tags;
                }
            }
            Message::Transform(action) => self.transform(action),
            Message::OpenLink => self.open_link(),
            Message::SaveSnippet | Message::Export if self.parked.is_some() => {}
            Message::SaveSnippet => self.save_snippet(),
            Message::CopyDraft => return self.copy_draft(),
            Message::TogglePopup => return self.toggle_popup(),
            Message::PopupClosed(id) => self.close_popup(id),
            Message::Config(config) => {
                self.set_sources(config.capture_images, config.capture_primary);
                self.config = config;
                self.apply_retention();
            }
            Message::Picture(id, action) => return self.process_picture(id, action),
            Message::PictureReady(epoch, popup, id, result) => {
                if epoch == self.picture_epoch {
                    self.picture_ready(popup, &id, result.as_deref());
                }
            }
            Message::Temporary => self.switch_session(),
            Message::Clean(recent) => self.clean(recent),
            Message::ImageDays => self.cycle_image_days(),
            Message::ImageCount => self.cycle_image_count(),
            Message::ExpiryTick => self.expire(),
            Message::PauseFor(minutes) => self.set_capture(Capture::Until(
                Instant::now() + Duration::from_mins(minutes),
            )),
            Message::Conceal => self.toggle_conceal(),
            Message::PinSelected => self.pin_selected(),
            Message::PauseCapture(true) => self.set_capture(Capture::Paused),
            Message::PauseCapture(false) => self.set_capture(Capture::Running),
            Message::ClipboardContent(epoch, content) => {
                return self.capture_content(epoch, content);
            }
            Message::Copy(id) => return self.copy_entry(&id, false, false),
            Message::Retry => return self.retry_copy(),
            Message::Copied(hash) => return self.finish_copy(hash),
            Message::Delete(id) => self.delete(&id),
            Message::UndoDelete => self.undo_delete(),
            Message::TogglePin(id) => self.toggle_pin(&id),
            Message::ToggleExpand(id) => self.toggle_expand(id),
            Message::ToggleHtmlView => self.expanded_html = !self.expanded_html,
            Message::TogglePrimary(enabled) => {
                self.set_sources(self.config.capture_images, enabled);
                self.write_config();
            }
            Message::ClearHistory => self.clear_history(),
            Message::ArmPurge => {
                self.settings.purge_armed = true;
                self.settings.purge_msg = None;
            }
            Message::CancelPurge => self.settings.purge_armed = false,
            Message::ConfirmPurge => self.confirm_purge(),
            Message::Search(search) => self.change_search(search),
            Message::NavUp => self.navigate(self.current.saturating_sub(1)),
            Message::NavDown => self.navigate(self.current + 1),
            Message::Activate(plain) => return self.activate(plain),
            Message::CapturedEnter(plain) => return self.check_search_focus(plain),
            Message::SearchActivated(popup, id, plain) => {
                if self.popup == Some(popup) && self.selected.as_ref() == Some(&id) {
                    return self.activate(plain);
                }
            }
            Message::ShowSettings(show) => self.show_settings(show),
            Message::HistorySize(direction) => self.history_size(direction),
            Message::PollRate(direction) => self.poll_rate(direction),
            Message::ExpireDays(direction) => self.expire_days(direction),
            Message::ToggleImages(enabled) => {
                self.set_sources(enabled, self.config.capture_primary);
                self.write_config();
            }
            Message::IgnoreInput(input) => self.settings.ignore_input = input,
            Message::IgnoreAdd => self.add_ignore_pattern(),
            Message::IgnoreRemove(pattern) => {
                self.config.ignore_patterns.retain(|p| p != &pattern);
                self.write_config();
            }
            Message::Export => self.settings.export_msg = Some(export_history(&self.history)),
        }
        Task::none()
    }

    fn toggle_mark(&mut self) {
        if let Some(id) = self.selected.clone() {
            if let Some(i) = self.marked.iter().position(|x| x == &id) {
                self.marked.remove(i);
            } else {
                self.marked.push(id);
            }
        }
    }

    fn merge_marked(&mut self, separator: &str) {
        let mut text = String::new();
        for (index, id) in self.marked.iter().enumerate() {
            let Some(entry) = self.history.get(id) else {
                return;
            };
            let gap = if index == 0 { "" } else { separator };
            if entry.kind != Kind::Text
                || text.len() + gap.len() + entry.text.len() > crate::history::MAX_ENTRY_BYTES
            {
                return;
            }
            text.push_str(gap);
            text.push_str(&entry.text);
        }
        if !self.marked.is_empty() {
            self.draft = Some(Draft::new(&text));
        }
    }

    fn copy_next(&mut self) -> AppTask {
        if let Some(id) = self.marked.first().cloned() {
            return self.copy_entry(&id, false, true);
        }
        Task::none()
    }

    fn retry_copy(&mut self) -> AppTask {
        if let Some((id, plain)) = self.retry.clone() {
            return self.copy_entry(&id, plain, self.queue_copy == QueueCopy::Retry);
        }
        Task::none()
    }

    // Both the search input and a focused toolbar button consume Enter.
    // A button already performed its action. Only search should also copy.
    fn check_search_focus(&self, plain: bool) -> AppTask {
        let (Some(popup), Some(id)) = (self.popup, self.selected.clone()) else {
            return Task::none();
        };
        cosmic::iced::widget::operation::is_focused(self.search_id.clone()).then(move |focused| {
            if focused {
                Task::done(cosmic::Action::from(Message::SearchActivated(
                    popup,
                    id.clone(),
                    plain,
                )))
            } else {
                Task::none()
            }
        })
    }

    fn activate(&mut self, plain: bool) -> AppTask {
        if !self.settings.open
            && self.popup.is_some()
            && self.draft.is_none()
            && let Some(id) = self.selected.clone()
        {
            return self.copy_entry(&id, plain, false);
        }
        Task::none()
    }

    fn edit_selected(&mut self) {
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

    fn edit_input(&mut self, a: widget::text_editor::Action) {
        if let Some(d) = &mut self.draft {
            d.content.perform(a);
            d.error = false;
        }
    }

    fn transform(&mut self, a: &str) {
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

    fn open_link(&self) {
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

    fn save_snippet(&mut self) {
        if let Some(d) = &mut self.draft {
            if self
                .history
                .save_snippet(d.old.as_deref(), &d.name, &d.tags, d.content.text())
            {
                self.undo_error = None;
                self.draft = None;
                self.search = "is:snippet ".into();
                self.selected = None;
            } else {
                d.error = true;
            }
        }
    }

    fn copy_draft(&mut self) -> AppTask {
        if let Some(d) = &mut self.draft
            && self.pending.is_none()
        {
            let text = d.content.text();
            if text.is_empty() || text.len() > crate::history::MAX_ENTRY_BYTES {
                d.error = true;
                return Task::none();
            }
            // Preserve a queued retry if this separate draft copy also fails.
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
        Task::none()
    }

    fn toggle_popup(&mut self) -> AppTask {
        self.draft = None;
        self.settings.purge_armed = false;
        if let Some(popup) = self.popup.take() {
            destroy_popup(popup)
        } else {
            let new_id = Id::unique();
            self.popup.replace(new_id);
            self.selected = None;
            self.expanded = None;
            self.expanded_html = false;
            self.search.clear();
            self.retry = None;
            self.settings.open = false;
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
                text_input::focus::<Message>(self.search_id.clone()).map(cosmic::Action::from),
            ])
        }
    }

    fn close_popup(&mut self, id: Id) {
        if self.popup.as_ref() == Some(&id) {
            self.popup = None;
            self.draft = None;
        }
    }

    fn escape(&mut self) -> AppTask {
        if self.draft.take().is_some() {
            return Task::none();
        }
        if self.settings.open {
            self.show_settings(false);
        } else if !self.search.is_empty() {
            self.change_search(String::new());
        } else if let Some(popup) = self.popup.take() {
            self.settings.purge_armed = false;
            return destroy_popup(popup);
        }
        Task::none()
    }

    fn process_picture(&self, id: String, action: &'static str) -> AppTask {
        let epoch = self.picture_epoch;
        if let Some(popup) = self.popup
            && let Some(e) = self.history.get(&id)
            && let Some(path) =
                crate::history::image_path(&crate::history::data_dir(), e.image.as_deref())
        {
            return Task::perform(
                async move {
                    Message::PictureReady(epoch, popup, id, crate::picture::run(path, action).await)
                },
                cosmic::Action::from,
            );
        }
        Task::none()
    }

    fn picture_ready(&mut self, popup: Id, id: &str, result: Option<&str>) {
        if self.popup == Some(popup)
            && self.expanded.as_deref() == Some(id)
            && self.history.get(id).is_some()
            && self.draft.is_none()
            && !self.settings.open
            && !self.conceal
        {
            let mut d = Draft::new(result.unwrap_or_default());
            d.error = result.is_none();
            self.draft = Some(d);
        }
    }

    fn switch_session(&mut self) {
        self.picture_epoch = self.picture_epoch.wrapping_add(1);
        self.capture_epoch = self.capture_epoch.wrapping_add(1);
        let discard_images = self.last_deleted.iter().any(|e| e.image.is_some());
        self.last_deleted.clear();
        if discard_images {
            // Dropping regular Undo also drops the last references to its image files.
            self.save_history();
        }
        self.undo_error = None;
        self.queue_copy = if self.pending.is_some() {
            // Keep the single-flight guard, but discard the old session's entry ID.
            self.pending = Some((String::new(), None));
            QueueCopy::PreviousSession
        } else {
            QueueCopy::Idle
        };
        self.marked.clear();
        self.draft = None;
        self.last_set = None;
        self.search.clear();
        self.settings.ignore_input.clear();
        self.selected = None;
        self.expanded = None;
        self.retry = None;
        self.settings.purge_armed = false;
        self.settings.export_msg = None;
        if let Some((saved, _)) = self.parked.take() {
            self.history = saved;
            self.apply_retention();
        } else {
            self.parked = Some((
                std::mem::take(&mut self.history),
                Instant::now() + Duration::from_mins(15),
            ));
        }
    }

    fn clean(&mut self, recent: bool) {
        self.capture_epoch = self.capture_epoch.wrapping_add(1);
        self.history.clean(recent);
        self.last_deleted.clear();
        self.save_history();
    }

    fn cycle_image_days(&mut self) {
        self.config.image_days = if self.config.image_days >= 30 {
            0
        } else {
            cycle(&EXPIRE_PRESETS, self.config.image_days, 1)
        };
        self.write_config();
        self.apply_retention();
    }

    fn cycle_image_count(&mut self) {
        self.config.image_count = if self.config.image_count >= 500 {
            0
        } else {
            cycle(&[0, 10, 50, 100, 500], self.config.image_count, 1)
        };
        self.write_config();
        self.apply_retention();
    }

    fn temporary_expired(&self) -> bool {
        self.parked
            .as_ref()
            .is_some_and(|(_, deadline)| *deadline <= Instant::now())
    }

    fn expire(&mut self) {
        if self.temporary_expired() {
            self.switch_session();
        } else {
            self.apply_retention();
        }
        if matches!(self.capture, Capture::Until(deadline) if deadline <= Instant::now()) {
            self.set_capture(Capture::Running);
        }
    }

    fn set_sources(&mut self, images: bool, primary: bool) {
        if self.config.capture_images != images || self.config.capture_primary != primary {
            // A subscription change cannot retract messages already queued by the old watcher.
            self.capture_epoch = self.capture_epoch.wrapping_add(1);
            self.config.capture_images = images;
            self.config.capture_primary = primary;
        }
    }

    fn set_capture(&mut self, mode: Capture) {
        if self.capture.paused() != mode.paused() {
            self.capture_epoch = self.capture_epoch.wrapping_add(1);
        }
        self.capture = mode;
    }

    fn capture_content(&mut self, epoch: u64, content: Clip) -> AppTask {
        if self.capture.paused() || epoch != self.capture_epoch {
            return Task::none();
        }
        if self.temporary_expired() {
            self.switch_session();
            return self.refresh_results(true, false);
        }
        let added = match content {
            Clip::Text { text, html } => {
                if self.last_set == Some(clipboard::hash_text(&text)) || text.trim().is_empty() {
                    return Task::none();
                }
                self.history
                    .add_text(text, html, &self.config.ignore_patterns)
            }
            Clip::Image { bytes, format } => {
                if !self.config.capture_images
                    || self.last_set == Some(clipboard::hash_bytes(&bytes))
                {
                    return Task::none();
                }
                if self.parked.is_some() {
                    self.history.add_volatile_image(bytes)
                } else {
                    self.history.add_image(&bytes, format.ext())
                }
            }
        };
        if added {
            self.last_set = None;
            self.config.enforce_limits(&mut self.history);
            self.save_history();
            return self.refresh_results(true, true);
        }
        Task::none()
    }

    fn finish_copy(&mut self, hash: Option<u64>) -> AppTask {
        if self.queue_copy == QueueCopy::PreviousSession {
            self.queue_copy = QueueCopy::Idle;
            self.pending = None;
            return Task::none();
        }
        if self
            .pending
            .as_ref()
            .is_some_and(|(id, open)| id.is_empty() && open.is_some() && *open == self.popup)
        {
            if let Some(d) = &mut self.draft {
                d.error = hash.is_none();
            }
            if hash.is_some() {
                self.draft = None;
            }
        }
        let advancing = self.queue_copy == QueueCopy::Pending;
        if hash.is_some() {
            self.queue_copy = QueueCopy::Idle;
        } else if advancing {
            self.queue_copy = QueueCopy::Retry;
        }
        if advancing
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
                self.save_history();
            }
            if popup == self.popup
                && let Some(open) = self.popup.take()
            {
                return destroy_popup(open);
            }
        }
        Task::none()
    }

    fn delete(&mut self, id: &str) {
        if let Some(removed) = self.history.delete(id) {
            self.undo_error = None;
            self.last_deleted.push(removed);
            if self.last_deleted.len() > 20 {
                self.last_deleted.remove(0);
            }
            self.save_history();
        }
        if self.expanded.as_deref() == Some(id) {
            self.expanded = None;
        }
    }

    fn undo_delete(&mut self) {
        self.apply_retention();
        self.undo_error = None;
        match self.history.undo_delete(&mut self.last_deleted) {
            Ok(true) => {
                self.config.enforce_limits(&mut self.history);
                self.save_history();
            }
            Ok(false) => {}
            Err(error) => self.undo_error = Some(error),
        }
    }

    fn pin_selected(&mut self) {
        if let Some(id) = self.selected.clone() {
            self.toggle_pin(&id);
        }
    }

    fn toggle_pin(&mut self, id: &str) {
        self.history.toggle_pin(id);
        self.config.enforce_limits(&mut self.history);
        self.save_history();
    }

    fn toggle_conceal(&mut self) {
        self.conceal = !self.conceal;
        self.expanded = None;
        self.expanded_html = false;
    }

    fn toggle_expand(&mut self, id: String) {
        if self.conceal {
            return;
        }
        self.selected = Some(id.clone());
        self.expanded = if self.expanded.as_deref() == Some(id.as_str()) {
            None
        } else {
            Some(id)
        };
        self.expanded_html = false;
    }

    fn clear_history(&mut self) {
        self.capture_epoch = self.capture_epoch.wrapping_add(1);
        self.history.clear();
        self.last_deleted.clear();
        self.save_history();
    }

    fn confirm_purge(&mut self) {
        if self.settings.purge_armed {
            self.settings.purge_armed = false;
            self.capture_epoch = self.capture_epoch.wrapping_add(1);
            self.settings.purge_msg = Some(match self.history.purge(&mut self.last_deleted) {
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

    fn change_search(&mut self, search: String) {
        self.search = search;
        self.selected = None;
        self.expanded = None;
        self.retry = None;
    }

    fn navigate(&mut self, next: usize) {
        if !self.settings.open
            && let Some(e) = self.results.get(next).and_then(|&i| self.history.at(i))
        {
            self.current = next;
            self.selected = Some(e.id.clone());
            self.expanded = None;
        }
    }

    fn show_settings(&mut self, show: bool) {
        self.settings.purge_armed = false;
        self.settings.open = show;
        self.settings.export_msg = None;
    }

    fn history_size(&mut self, direction: i32) {
        let next = cycle(&SIZE_PRESETS, self.config.history_size, direction);
        if next != self.config.history_size {
            self.config.history_size = next;
            self.write_config();
            self.apply_retention();
        }
    }

    fn poll_rate(&mut self, direction: i32) {
        let next = cycle(&POLL_PRESETS, self.config.poll_ms, direction);
        if next != self.config.poll_ms {
            self.config.poll_ms = next;
            self.write_config();
        }
    }

    fn expire_days(&mut self, direction: i32) {
        let next = cycle(&EXPIRE_PRESETS, self.config.expire_days, direction);
        if next != self.config.expire_days {
            self.config.expire_days = next;
            self.write_config();
            self.apply_retention();
        }
    }

    fn add_ignore_pattern(&mut self) {
        let pattern = self.settings.ignore_input.trim().to_string();
        if !pattern.is_empty() && !self.config.ignore_patterns.contains(&pattern) {
            self.config.ignore_patterns.push(pattern);
            self.write_config();
        }
        self.settings.ignore_input.clear();
    }
}
