//! Messages the user queued in a conversation while its agent works.
//!
//! Oak holds them, not the harness, so they can still be edited, put in
//! another order or taken back. When a turn ends on its own the first one is
//! sent as the next prompt. A turn that was interrupted or failed, or a
//! harness that went away mid-turn, pauses the queue instead, so nothing the
//! user wrote before stopping the agent goes out behind their back.
//!
//! The queue is kept in the session log, which is how it reads the same after
//! a restart and on every client. User actions are "in" events, a pause Oak
//! makes is an "oak" one:
//!   `queue_add` {id, text}, `queue_edit` {id, text}, `queue_remove` {id},
//!   `queue_move` {id, index}, `queue_clear`, `queue_hold` {held, why?}.
//! A prompt sent from the queue is a `user` event with `queued: id`, which
//! takes the message off. The interface follows the same events (reducer.ts).

use serde::Deserialize;
use serde_json::Value;

#[derive(Clone, Debug, PartialEq)]
pub struct Queued {
    pub id: String,
    pub text: String,
}

#[derive(Default, Clone, Debug, PartialEq)]
pub struct Queue {
    pub items: Vec<Queued>,
    /// Nothing is sent when a turn ends until the user resumes the queue.
    pub held: bool,
}

/// What the user does to a conversation's queue.
#[derive(Deserialize, Debug, Clone, PartialEq)]
#[serde(tag = "op", rename_all = "snake_case")]
pub enum Action {
    /// Queue a message. With nothing running and nothing queued it is sent now.
    Add { text: String },
    Edit { item: String, text: String },
    Remove { item: String },
    /// Put a message at `index` in the queue.
    Move { item: String, index: usize },
    Clear,
    /// Send a queued message into the running turn now, or as a prompt of its
    /// own when no turn runs.
    Steer { item: String },
    /// Stop the running turn and send this message as the next prompt.
    Now { item: String },
    /// Pause the queue, or resume it. Resumed while no turn runs, it sends the next message.
    Hold { held: bool },
}

impl Action {
    /// Whether the action may deliver a prompt, which needs the session's machine.
    pub fn may_send(&self) -> bool {
        matches!(self, Action::Add { .. } | Action::Steer { .. } | Action::Now { .. } | Action::Hold { held: false })
    }
}

impl Queue {
    pub fn get(&self, id: &str) -> Option<&Queued> {
        self.items.iter().find(|q| q.id == id)
    }

    pub fn first(&self) -> Option<&Queued> {
        self.items.first()
    }

    /// Follow one logged event of the conversation.
    pub fn note(&mut self, kind: &str, data: &Value) {
        if kind != "in" && kind != "oak" {
            return;
        }
        let id = data["id"].as_str().unwrap_or_default();
        match data["type"].as_str().unwrap_or_default() {
            "queue_add" if kind == "in" => {
                if !id.is_empty() && self.get(id).is_none() {
                    let text = data["text"].as_str().unwrap_or_default().to_string();
                    self.items.push(Queued { id: id.to_string(), text });
                }
            }
            "queue_edit" => {
                if let (Some(item), Some(text)) = (self.items.iter_mut().find(|q| q.id == id), data["text"].as_str()) {
                    item.text = text.to_string();
                }
            }
            "queue_remove" => self.items.retain(|q| q.id != id),
            "queue_move" => {
                if let Some(from) = self.items.iter().position(|q| q.id == id) {
                    let item = self.items.remove(from);
                    let to = (data["index"].as_u64().unwrap_or(0) as usize).min(self.items.len());
                    self.items.insert(to, item);
                }
            }
            "queue_clear" => self.items.clear(),
            "queue_hold" => self.held = data["held"].as_bool().unwrap_or(false),
            "user" if kind == "in" => {
                if let Some(queued) = data["queued"].as_str() {
                    self.items.retain(|q| q.id != queued);
                }
            }
            _ => return,
        }
        // An empty queue has nothing to hold back. What is queued next is sent
        // as usual, not kept back by a pause the user can no longer see.
        if self.items.is_empty() {
            self.held = false;
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn follow(events: &[(&str, Value)]) -> Queue {
        let mut queue = Queue::default();
        for (kind, data) in events {
            queue.note(kind, data);
        }
        queue
    }

    fn texts(queue: &Queue) -> Vec<&str> {
        queue.items.iter().map(|q| q.text.as_str()).collect()
    }

    #[test]
    fn messages_are_queued_edited_moved_and_taken_off() {
        let queue = follow(&[
            ("in", json!({ "type": "queue_add", "id": "a", "text": "first" })),
            ("in", json!({ "type": "queue_add", "id": "b", "text": "second" })),
            ("in", json!({ "type": "queue_add", "id": "c", "text": "third" })),
            ("in", json!({ "type": "queue_edit", "id": "b", "text": "second, edited" })),
            ("in", json!({ "type": "queue_move", "id": "c", "index": 0 })),
            ("in", json!({ "type": "queue_remove", "id": "a" })),
        ]);
        assert_eq!(texts(&queue), ["third", "second, edited"]);
        // A move past the end puts the message last.
        let mut moved = queue.clone();
        moved.note("in", &json!({ "type": "queue_move", "id": "c", "index": 9 }));
        assert_eq!(texts(&moved), ["second, edited", "third"]);
    }

    #[test]
    fn a_prompt_sent_from_the_queue_takes_its_message_off() {
        let queue = follow(&[
            ("in", json!({ "type": "queue_add", "id": "a", "text": "first" })),
            ("in", json!({ "type": "queue_add", "id": "b", "text": "second" })),
            ("in", json!({ "type": "user", "text": "something typed" })),
            ("in", json!({ "type": "user", "text": "first", "queued": "a" })),
        ]);
        assert_eq!(texts(&queue), ["second"]);
    }

    #[test]
    fn a_pause_lasts_until_resumed_or_the_queue_is_empty() {
        let mut queue = follow(&[
            ("in", json!({ "type": "queue_add", "id": "a", "text": "first" })),
            ("oak", json!({ "type": "queue_hold", "held": true, "why": "interrupted" })),
        ]);
        assert!(queue.held);
        queue.note("in", &json!({ "type": "queue_hold", "held": false }));
        assert!(!queue.held);
        queue.note("in", &json!({ "type": "queue_hold", "held": true }));
        queue.note("in", &json!({ "type": "queue_clear" }));
        assert!(queue.items.is_empty() && !queue.held);
    }

    #[test]
    fn other_events_leave_it_alone() {
        let mut queue = follow(&[("in", json!({ "type": "queue_add", "id": "a", "text": "first" }))]);
        let before = queue.clone();
        // A harness event that happens to look like one of Oak's is not.
        queue.note("h", &json!({ "type": "queue_clear" }));
        queue.note("oak", &json!({ "type": "turn_end", "turn": 3 }));
        queue.note("in", &json!({ "type": "interrupt" }));
        assert_eq!(queue, before);
    }

    #[test]
    fn actions_read_as_the_interface_sends_them() {
        let read = |v: Value| serde_json::from_value::<Action>(v).unwrap();
        assert_eq!(read(json!({ "op": "add", "text": "hi" })), Action::Add { text: "hi".into() });
        assert_eq!(read(json!({ "op": "move", "item": "a", "index": 2 })), Action::Move { item: "a".into(), index: 2 });
        assert_eq!(read(json!({ "op": "hold", "held": false })), Action::Hold { held: false });
        assert_eq!(read(json!({ "op": "clear" })), Action::Clear);
        assert!(read(json!({ "op": "now", "item": "a" })).may_send());
        assert!(!read(json!({ "op": "remove", "item": "a" })).may_send());
    }
}
