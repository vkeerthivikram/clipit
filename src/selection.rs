//! Bind MIME discovery and payload reads to one Wayland selection offer.
use std::collections::HashMap;
use std::fs::File;
use std::io::{self, Read as _};
use std::os::fd::{AsFd as _, BorrowedFd};
use std::time::{Duration, Instant};

use rustix::event::{PollFd, PollFlags, Timespec, poll};
use wayland_client::backend::ObjectId;
use wayland_client::globals::{GlobalListContents, registry_queue_init};
use wayland_client::protocol::{wl_registry::WlRegistry, wl_seat::WlSeat};
use wayland_client::{
    Connection, Dispatch, Proxy, QueueHandle, delegate_noop, event_created_child,
};
use wayland_protocols::ext::data_control::v1::client::{
    ext_data_control_device_v1 as ext_device, ext_data_control_manager_v1::ExtDataControlManagerV1,
    ext_data_control_offer_v1 as ext_offer,
};
use wayland_protocols_wlr::data_control::v1::client::{
    zwlr_data_control_device_v1 as wlr_device,
    zwlr_data_control_manager_v1::ZwlrDataControlManagerV1,
    zwlr_data_control_offer_v1 as wlr_offer,
};

const TRANSFER_TIMEOUT: Duration = Duration::from_millis(500);

enum Offer {
    Ext(ext_offer::ExtDataControlOfferV1),
    Wlr(wlr_offer::ZwlrDataControlOfferV1),
}

impl Offer {
    fn id(&self) -> ObjectId {
        match self {
            Self::Ext(offer) => offer.id(),
            Self::Wlr(offer) => offer.id(),
        }
    }

    fn receive(&self, mime: String, fd: BorrowedFd<'_>) {
        match self {
            Self::Ext(offer) => offer.receive(mime, fd),
            Self::Wlr(offer) => offer.receive(mime, fd),
        }
    }
}

#[derive(Default)]
struct State {
    mime: HashMap<ObjectId, Vec<String>>,
    events: Vec<(bool, Option<Offer>)>,
    finished: bool,
}

impl State {
    // A NULL selection event confirms an empty clipboard. No event (or a
    // finished device) means this connection cannot establish a baseline.
    fn current(&self, primary: bool) -> Option<&Option<Offer>> {
        if self.finished {
            return None;
        }
        self.events
            .iter()
            .rev()
            .find(|(is_primary, _)| *is_primary == primary)
            .map(|(_, offer)| offer)
    }
}

delegate_noop!(State: ignore WlSeat);
delegate_noop!(State: ignore ExtDataControlManagerV1);
delegate_noop!(State: ignore ZwlrDataControlManagerV1);

impl Dispatch<WlRegistry, GlobalListContents> for State {
    fn event(
        _: &mut Self,
        _: &WlRegistry,
        _: <WlRegistry as Proxy>::Event,
        _: &GlobalListContents,
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
    }
}

macro_rules! dispatch_selection {
    ($device:ty, $device_module:ident, $offer:ty, $offer_module:ident, $variant:ident) => {
        impl Dispatch<$device, ()> for State {
            fn event(
                state: &mut Self, _: &$device, event: $device_module::Event,
                _: &(), _: &Connection, _: &QueueHandle<Self>,
            ) {
                use $device_module::Event;
                match event {
                    Event::Selection { id } => state.events.push((false, id.map(Offer::$variant))),
                    Event::PrimarySelection { id } => state.events.push((true, id.map(Offer::$variant))),
                    Event::Finished => state.finished = true,
                    _ => {}
                }
            }

            event_created_child!(State, $device, [
                $device_module::EVT_DATA_OFFER_OPCODE => ($offer, ()),
            ]);
        }

        impl Dispatch<$offer, ()> for State {
            fn event(
                state: &mut Self, offer: &$offer, event: $offer_module::Event,
                _: &(), _: &Connection, _: &QueueHandle<Self>,
            ) {
                if let $offer_module::Event::Offer { mime_type } = event {
                    state.mime.entry(offer.id()).or_default().push(mime_type);
                }
            }
        }
    };
}

dispatch_selection!(
    ext_device::ExtDataControlDeviceV1,
    ext_device,
    ext_offer::ExtDataControlOfferV1,
    ext_offer,
    Ext
);
dispatch_selection!(
    wlr_device::ZwlrDataControlDeviceV1,
    wlr_device,
    wlr_offer::ZwlrDataControlOfferV1,
    wlr_offer,
    Wlr
);

fn sensitive(types: &[String]) -> bool {
    // This is a desktop clipboard convention, not a universal secret detector.
    types
        .iter()
        .any(|mime| mime.eq_ignore_ascii_case("x-kde-passwordManagerHint"))
}

fn is_html(mime: &str) -> bool {
    mime.split(';')
        .next()
        .is_some_and(|base| base.trim().eq_ignore_ascii_case("text/html"))
}

fn text_type(types: &[String]) -> Option<&str> {
    let types = || types.iter().map(String::as_str);
    for preferred in ["text/plain;charset=utf-8", "UTF8_STRING", "text/plain"] {
        if let Some(mime) = types().find(|mime| mime.eq_ignore_ascii_case(preferred)) {
            return Some(mime);
        }
    }
    // Preserve other textual formats, but never treat HTML as a plain-text
    // alternative: doing so would hide HTML-only copies from image fallback.
    types().find(|mime| {
        !is_html(mime)
            && (matches!(*mime, "TEXT" | "STRING")
                || mime.starts_with("text/")
                || mime.contains("json")
                || ["script", "xml", "yaml", "csv", "ini"]
                    .iter()
                    .any(|suffix| mime.ends_with(suffix)))
    })
}

pub enum Payload {
    /// Confirmed empty selection or an offer intentionally excluded from capture.
    Empty,
    Text {
        text: String,
        html: Option<String>,
    },
    Image(Vec<u8>),
}

fn connect(primary: bool) -> Option<(wayland_client::EventQueue<State>, State)> {
    let connection = Connection::connect_to_env().ok()?;
    let (globals, mut queue) = registry_queue_init::<State>(&connection).ok()?;
    let handle = queue.handle();
    // Bind just one seat, like the previous unspecified-seat capture.
    let seat_name = globals
        .contents()
        .clone_list()
        .into_iter()
        .find(|global| global.interface == "wl_seat")?
        .name;
    let seat: WlSeat = globals.registry().bind(seat_name, 1, &handle, ());
    let mut state = State::default();
    if let Ok(manager) = globals.bind::<ExtDataControlManagerV1, _, _>(&handle, 1..=1, ()) {
        manager.get_data_device(&seat, &handle, ());
    } else {
        let min_version = if primary { 2 } else { 1 };
        let manager = globals
            .bind::<ZwlrDataControlManagerV1, _, _>(&handle, min_version..=2, ())
            .ok()?;
        manager.get_data_device(&seat, &handle, ());
    }
    queue.roundtrip(&mut state).ok()?;
    Some((queue, state))
}

pub fn owns(marker: &str, primary: bool) -> bool {
    let Some((_, state)) = connect(primary) else {
        return false;
    };
    state
        .current(primary)
        .and_then(Option::as_ref)
        .and_then(|o| state.mime.get(&o.id()))
        .is_some_and(|types| types.iter().any(|t| t == marker))
}

pub fn events(primary: bool, images: bool, tx: &tokio::sync::mpsc::Sender<Payload>) -> Option<()> {
    let (mut queue, mut state) = connect(primary)?;
    // Never transfer the initial selection (including on resume).
    let mut baseline = true;
    while !state.finished && !tx.is_closed() {
        for (is_primary, offer) in std::mem::take(&mut state.events) {
            let Some(offer) = offer else { continue };
            let types = state.mime.remove(&offer.id()).unwrap_or_default();
            if !baseline
                && (!is_primary || primary)
                && !tx.is_closed()
                && let Some(payload) = transfer(&queue, &offer, &types, is_primary, images)
                && !matches!(payload, Payload::Empty)
            {
                tx.blocking_send(payload).ok()?;
            }
            match offer {
                Offer::Ext(o) => o.destroy(),
                Offer::Wlr(o) => o.destroy(),
            }
        }
        baseline = false;
        queue.flush().ok()?;
        if let Some(guard) = queue.prepare_read() {
            let timeout = Timespec {
                tv_sec: 1,
                tv_nsec: 0,
            };
            let mut fds = [PollFd::from_borrowed_fd(
                guard.connection_fd(),
                PollFlags::IN,
            )];
            if poll(&mut fds, Some(&timeout)).ok()? == 0 {
                continue;
            }
            guard.read().ok()?;
        }
        queue.dispatch_pending(&mut state).ok()?;
    }
    Some(())
}

/// None means no reliable observation, including a failed HTML transfer.
pub fn read(primary: bool, capture_images: bool) -> Option<Payload> {
    let (queue, state) = connect(primary)?;
    let Some(offer) = state.current(primary)? else {
        return Some(Payload::Empty);
    };
    let types = state.mime.get(&offer.id())?;
    transfer(&queue, offer, types, primary, capture_images)
}

fn transfer(
    queue: &wayland_client::EventQueue<State>,
    offer: &Offer,
    types: &[String],
    primary: bool,
    capture_images: bool,
) -> Option<Payload> {
    if sensitive(types)
        || types
            .iter()
            .any(|t| t.starts_with("application/x-clipit-owner-"))
    {
        return Some(Payload::Empty);
    }
    let (mime, html, limit, is_text) = if let Some(mime) = text_type(types) {
        let html = if primary {
            None
        } else {
            types.iter().find(|t| is_html(t)).map(String::as_str)
        };
        (mime, html, crate::history::MAX_ENTRY_BYTES, true)
    } else if capture_images && !primary {
        let Some(mime) = [
            "image/png",
            "image/jpeg",
            "image/gif",
            "image/webp",
            "image/bmp",
        ]
        .into_iter()
        .find(|mime| types.iter().any(|t| t == mime)) else {
            return Some(Payload::Empty);
        };
        (mime, None, crate::history::MAX_IMAGE_BYTES, false)
    } else {
        return Some(Payload::Empty);
    };
    let start = |mime: &str| -> Option<File> {
        let (reader, writer) = rustix::pipe::pipe_with(rustix::pipe::PipeFlags::CLOEXEC).ok()?;
        offer.receive(mime.to_owned(), writer.as_fd());
        Some(File::from(reader))
    };
    // Submit both requests on the same offer before dispatching further
    // selection events. Never look up the selection again for HTML.
    let mut data = start(mime)?;
    let rich = match html {
        Some(mime) => Some(start(mime)?),
        None => None,
    };
    queue.flush().ok()?;
    let deadline = Instant::now() + TRANSFER_TIMEOUT;
    let bytes = read_bounded(&mut data, limit, deadline).ok()?;
    if is_text {
        text_payload(bytes, rich, deadline)
    } else {
        Some(Payload::Image(bytes))
    }
}

fn text_payload(bytes: Vec<u8>, rich: Option<File>, deadline: Instant) -> Option<Payload> {
    let text = String::from_utf8(bytes).ok()?;
    // An advertised HTML alternative must arrive before comparing samples.
    // Otherwise the same plain text with recovered HTML looks like a new copy.
    let html = match rich {
        Some(mut pipe) => {
            let data = read_bounded(&mut pipe, crate::history::MAX_ENTRY_BYTES, deadline).ok()?;
            Some(String::from_utf8(data).ok()?)
        }
        None => None,
    };
    Some(Payload::Text { text, html })
}

fn read_bounded(file: &mut File, limit: usize, deadline: Instant) -> io::Result<Vec<u8>> {
    struct Timed<'a>(&'a mut File, Instant);
    impl io::Read for Timed<'_> {
        fn read(&mut self, buffer: &mut [u8]) -> io::Result<usize> {
            loop {
                let remaining = self.1.saturating_duration_since(Instant::now());
                if remaining.is_zero() {
                    return Err(io::ErrorKind::TimedOut.into());
                }
                let timeout = Timespec {
                    tv_sec: i64::try_from(remaining.as_secs()).unwrap_or(i64::MAX),
                    tv_nsec: i64::from(remaining.subsec_nanos()),
                };
                let mut fds = [PollFd::new(&*self.0, PollFlags::IN)];
                match poll(&mut fds, Some(&timeout)) {
                    Ok(0) => return Err(io::ErrorKind::TimedOut.into()),
                    Ok(_) => return self.0.read(buffer),
                    Err(rustix::io::Errno::INTR) => {}
                    Err(error) => return Err(error.into()),
                }
            }
        }
    }
    let mut data = Vec::new();
    Timed(file, deadline)
        .take((limit as u64).saturating_add(1))
        .read_to_end(&mut data)?;
    if data.len() > limit {
        return Err(io::ErrorKind::InvalidData.into());
    }
    Ok(data)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::Write as _;

    #[test]
    fn only_a_reported_null_selection_confirms_empty() {
        let mut state = State::default();
        assert!(state.current(false).is_none());
        state.events.push((false, None));
        assert!(matches!(state.current(false), Some(None)));
        assert!(state.current(true).is_none());
        state.finished = true;
        assert!(state.current(false).is_none());
    }

    #[test]
    fn failed_html_read_does_not_create_a_plain_text_sample() {
        let (reader, writer) = rustix::pipe::pipe().unwrap();
        File::from(writer).write_all(b"<b>B</b>").unwrap();
        assert!(text_payload(b"B".to_vec(), Some(reader.into()), Instant::now()).is_none());
        assert!(matches!(
            text_payload(b"B".to_vec(), None, Instant::now()),
            Some(Payload::Text { html: None, .. })
        ));
    }

    #[test]
    fn secret_marker_overrides_available_plain_text() {
        let types = ["text/plain".into(), "x-kde-passwordManagerHint".into()];
        assert!(sensitive(&types));
        assert!(!sensitive(&types[..1]));
        assert_eq!(text_type(&types), Some("text/plain"));
    }

    #[test]
    fn mime_selection_keeps_html_distinct_from_plain_text() {
        assert_eq!(text_type(&["text/html".into()]), None);
        assert_eq!(text_type(&["Text/HTML;param=xml".into()]), None);
        assert_eq!(
            text_type(&["text/html".into(), "text/plain".into()]),
            Some("text/plain")
        );
    }

    #[test]
    fn expired_deadline_does_not_consume_buffered_data() {
        let (reader, writer) = rustix::pipe::pipe().unwrap();
        File::from(writer).write_all(b"sample").unwrap();
        let mut reader = File::from(reader);
        assert_eq!(
            read_bounded(&mut reader, 10, Instant::now())
                .unwrap_err()
                .kind(),
            io::ErrorKind::TimedOut,
        );
        assert_eq!(
            read_bounded(&mut reader, 10, Instant::now() + TRANSFER_TIMEOUT).unwrap(),
            b"sample",
        );
    }

    #[test]
    fn bounded_pipe_accepts_eof_and_rejects_oversize() {
        for (payload, limit, passes) in [(b"ok".as_slice(), 2, true), (b"over", 3, false)] {
            let (r, w) = rustix::pipe::pipe().unwrap();
            File::from(w).write_all(payload).unwrap();
            let result = read_bounded(&mut File::from(r), limit, Instant::now() + TRANSFER_TIMEOUT);
            if passes {
                assert_eq!(result.unwrap(), payload);
            } else {
                assert_eq!(result.unwrap_err().kind(), io::ErrorKind::InvalidData);
            }
        }
    }
}
