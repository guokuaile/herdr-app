//! Volatile, opt-in diagnostics. Only the Settings frame can read this buffer.
use serde_json::{Value, json};
use std::cell::RefCell;
use std::collections::VecDeque;
use std::time::{SystemTime, UNIX_EPOCH};

const LIMIT: usize = 256;

thread_local! {
    static EVENTS: RefCell<Option<VecDeque<Value>>> = const { RefCell::new(None) };
}

#[derive(Clone, Copy)]
pub enum Event {
    Started,
    Ended,
    Commit,
    Find,
    NoChannel,
    Queued,
    Rejected,
}

pub fn record(pane: u64, focused: bool, event: Event) {
    EVENTS.with_borrow_mut(|buffer| {
        let Some(events) = buffer else { return };
        let event = match event {
            Event::Started => "preedit started",
            Event::Ended => "preedit ended",
            Event::Commit => "commit received",
            Event::Find => "find field focused",
            Event::NoChannel => "no channel",
            Event::Queued => "queued",
            Event::Rejected => "queue rejected",
        };
        if events.len() == LIMIT {
            events.pop_front();
        }
        let at = SystemTime::now().duration_since(UNIX_EPOCH).unwrap_or_default().as_millis() as u64;
        events.push_back(json!({ "at":at, "pane":pane, "event":event, "focused":focused }));
    });
}

pub fn settings(action: &str) -> Value {
    if !cfg!(target_os = "macos") {
        return Value::Null;
    }
    EVENTS.with_borrow_mut(|buffer| {
        match action {
            "start" => { buffer.get_or_insert_with(|| VecDeque::with_capacity(LIMIT)); }
            "stop" => *buffer = None,
            "read" => {}
            _ => return Value::Null,
        }
        match buffer {
            Some(events) => json!({"enabled":true, "events":events}),
            None => json!({"enabled":false, "events":[]}),
        }
    })
}

#[cfg(all(test, target_os = "macos"))]
mod tests {
    use super::*;

    #[test]
    fn ime_trace_is_bounded_and_stop_discards_every_event() {
        record(1, true, Event::Commit);
        assert_eq!(settings("read"), json!({"enabled":false,"events":[]}));
        settings("start");
        for pane in 0..=256 {
            record(pane, false, Event::Started);
        }
        let data = settings("read");
        let rows = data["events"].as_array().unwrap();
        assert_eq!(rows.len(), LIMIT);
        assert_eq!(rows[0]["pane"], 1);
        assert_eq!(rows[255]["pane"], 256);
        for row in rows {
            assert!(row["at"].is_u64());
            assert_eq!(row, &json!({"event":"preedit started","pane":row["pane"],"focused":false,"at":row["at"]}));
        }
        settings("stop");
        assert_eq!(settings("start")["events"], json!([]));
        settings("stop");
    }
}
