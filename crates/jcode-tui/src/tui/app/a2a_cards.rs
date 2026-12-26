//! Local peer directory. Discovery is user-initiated, never part of a render tick.
use super::App;
use crate::tui::InlineViewState;
use crossterm::event::{KeyCode, KeyModifiers};
use serde_json::Value;
use std::time::{Duration, SystemTime};
use tokio::sync::oneshot;
use unicode_width::UnicodeWidthChar;

const TITLE: &str = "A2A · Agents";

pub(super) struct Deck {
    cards: Vec<Card>,
    selected: usize,
}
struct Card {
    alias: String,
    state: State,
}
enum State {
    Registered,
    Loading(oneshot::Receiver<Details>),
    Checked(Details),
    Failed,
}

// Treat the Agent Card as untrusted display text, never as composer input.
fn label(value: &Value, limit: usize) -> String {
    let mut remaining = limit;
    value
        .as_str()
        .unwrap_or_default()
        .chars()
        .filter_map(|ch| {
            let width = ch.width()?;
            (width > 0 && !matches!(ch, '\u{2028}' | '\u{2029}')).then_some((ch, width))
        })
        .map_while(|(ch, width)| {
            remaining = remaining.checked_sub(width)?;
            Some(ch)
        })
        .collect()
}

struct Details {
    checked: SystemTime,
    summary: Vec<String>,
    skills: Vec<String>,
    first: usize,
}

fn details(card: &Value) -> Option<Details> {
    let name = label(&card["name"], 36);
    if name.trim().is_empty() {
        return None;
    }
    let skills = card["skills"]
        .as_array()
        .map(Vec::as_slice)
        .unwrap_or_default();
    let streaming = if card["capabilities"]["streaming"] == true {
        "yes"
    } else {
        "no"
    };
    Some(Details {
        checked: SystemTime::now(),
        first: 0,
        summary: vec![
            format!("{}  {}", name, label(&card["version"], 14)),
            label(&card["description"], 64),
            format!("Streaming: {streaming}   Skills: {}", skills.len()),
        ],
        skills: skills
            .iter()
            .take(256)
            .map(|s| label(&s["name"], 16))
            .filter(|s| !s.is_empty())
            .collect(),
    })
}

impl Card {
    fn refresh(&mut self) {
        if matches!(self.state, State::Loading(_)) {
            return;
        }
        let Ok(runtime) = tokio::runtime::Handle::try_current() else {
            self.state = State::Failed;
            return;
        };
        let alias = self.alias.clone();
        let (tx, rx) = oneshot::channel();
        self.state = State::Loading(rx);
        runtime.spawn(async move {
            let Ok(peer) = crate::tool::resolve_a2a_peer(&alias) else {
                return;
            };
            let discovery = crate::a2a::request(
                &peer.endpoint,
                peer.token.as_deref(),
                "discover",
                None,
                None,
                None,
                &|_| {},
            );
            let mut tx = tx;
            tokio::select! {
                _ = tx.closed() => (),
                result = tokio::time::timeout(Duration::from_secs(8), discovery) => {
                    if let Ok(Ok(card)) = result && let Some(info) = details(&card) {
                        let _ = tx.send(info);
                    }
                }
            }
        });
    }
}

impl Deck {
    fn view(&self) -> InlineViewState {
        let card = &self.cards[self.selected];
        let (status, extra) = match &card.state {
            State::Registered => ("○ Not checked".into(), vec!["R · fetch Agent Card".into()]),
            State::Loading(_) => ("◌ Checking…".into(), vec![]),
            State::Checked(info) => {
                let mut lines = info.summary.clone();
                if !info.skills.is_empty() {
                    let end = (info.first + 3).min(info.skills.len());
                    lines.push(format!(
                        "{}–{}  {}",
                        info.first + 1,
                        end,
                        info.skills[info.first..end].join(", ")
                    ));
                }
                (
                    format!(
                        "● Checked at {}",
                        chrono::DateTime::<chrono::Local>::from(info.checked).format("%H:%M:%S")
                    ),
                    lines,
                )
            }
            State::Failed => (
                "× Unavailable".into(),
                vec!["Check endpoint and credentials. R · retry".into()],
            ),
        };
        let mut lines = vec![format!("{}   {}", card.alias, status)];
        lines.extend(extra.into_iter().filter(|s| !s.is_empty()));
        if matches!(&card.state, State::Checked(info) if info.skills.len()>3) {
            lines.push("Tab · more skills".into());
        }
        lines.push("←→ agent  R refresh  Enter draft  Esc".into());
        InlineViewState {
            title: TITLE.into(),
            status: Some(format!("{}/{}", self.selected + 1, self.cards.len())),
            lines,
        }
    }
}

impl App {
    pub(super) fn handle_a2a_command(&mut self, text: &str) -> bool {
        let mut words = text.split_whitespace();
        if words.next() != Some("/a2a") {
            return false;
        }
        if super::commands_dispatch::ssh_local_action_blocked(self, "A2A") {
            return true;
        }
        let alias = words.next();
        let aliases = match crate::tool::list_a2a_peers() {
            Ok(v) if !v.is_empty() => v,
            result => {
                self.set_status_notice(if result.is_ok() {
                    "No agents: configure agents in ~/.jcode/a2a.json"
                } else {
                    "Could not read a2a.json"
                });
                return true;
            }
        };
        let selected = aliases
            .iter()
            .position(|a| alias.is_none_or(|name| a == name));
        let Some(selected) = selected.filter(|_| words.next().is_none()) else {
            self.set_status_notice("/a2a [alias] · choose a registered agent");
            return true;
        };
        let cards = aliases
            .into_iter()
            .map(|alias| Card {
                alias,
                state: State::Registered,
            })
            .collect();
        let deck = Deck { cards, selected };
        self.inline_interactive_state = None;
        self.inline_view_state = Some(deck.view());
        self.a2a_cards = Some(deck);
        true
    }
    fn active_deck(&mut self) -> Option<&mut Deck> {
        if self
            .inline_view_state
            .as_ref()
            .is_none_or(|v| v.title != TITLE)
            || self.inline_interactive_state.is_some()
        {
            self.a2a_cards = None;
        }
        self.a2a_cards.as_mut()
    }
    pub(super) fn poll_a2a_cards(&mut self) -> bool {
        if self.a2a_cards.is_none() {
            return false;
        }
        let Some(deck) = self.active_deck() else {
            return false;
        };
        let card = &mut deck.cards[deck.selected];
        let State::Loading(rx) = &mut card.state else {
            return false;
        };
        card.state = match rx.try_recv() {
            Ok(info) => State::Checked(info),
            Err(oneshot::error::TryRecvError::Empty) => return false,
            Err(_) => State::Failed,
        };
        self.inline_view_state = Some(deck.view());
        true
    }
    pub(super) fn handle_a2a_key(&mut self, code: KeyCode, modifiers: KeyModifiers) -> bool {
        if self.a2a_cards.is_none()
            || modifiers.intersects(KeyModifiers::CONTROL | KeyModifiers::ALT)
        {
            return false;
        }
        let Some(deck) = self.active_deck() else {
            return false;
        };
        let count = deck.cards.len();
        match code {
            KeyCode::Left | KeyCode::Up => deck.selected = (deck.selected + count - 1) % count,
            KeyCode::Right | KeyCode::Down => deck.selected = (deck.selected + 1) % count,
            KeyCode::Tab => {
                if let State::Checked(info) = &mut deck.cards[deck.selected].state {
                    info.first = if info.first + 3 < info.skills.len() {
                        info.first + 3
                    } else {
                        0
                    };
                }
            }
            KeyCode::Char('r' | 'R') => deck.cards[deck.selected].refresh(),
            _ => {
                let alias = deck.cards[deck.selected].alias.clone();
                self.a2a_cards = None;
                self.inline_view_state = None;
                if code == KeyCode::Enter {
                    super::input::insert_input_text(
                        self,
                        &format!("Send via A2A to agent {alias}: "),
                    );
                    return true;
                }
                return code == KeyCode::Esc;
            }
        }
        self.inline_view_state = Some(deck.view());
        true
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;
    use unicode_width::UnicodeWidthStr;

    #[test]
    fn a2a_card_sanitizes_remote_text_and_limits_cell_width() {
        assert!(details(&json!({"name":"\n"})).is_none());
        let d = details(
            &json!({"name":"test\u{1b}\nfoo", "description":"界".repeat(200),"secret":"secret"}),
        )
        .unwrap();
        assert_eq!(d.summary[0].trim(), "testfoo");
        assert_eq!(d.summary[1].width(), 64);
        assert!(!d.summary.join("").contains("secret"));
    }

    #[test]
    fn a2a_cards_navigate_and_prepare_only_an_editable_alias() {
        let mut app = super::super::tests::create_test_app();
        let info = details(&json!({"name":"untrusted", "skills":[{"name":"a"},{"name":"b"},{"name":"c"},{"name":"d"}]})).unwrap();
        let deck = Deck {
            selected: 0,
            cards: vec![
                Card {
                    alias: "alpha".into(),
                    state: State::Registered,
                },
                Card {
                    alias: "beta".into(),
                    state: State::Checked(info),
                },
            ],
        };
        app.inline_view_state = Some(deck.view());
        app.a2a_cards = Some(deck);
        let keys = KeyModifiers::NONE;
        assert!(app.handle_a2a_key(KeyCode::Left, keys));
        assert!(app.handle_a2a_key(KeyCode::Tab, keys));
        assert!(
            app.inline_view_state
                .as_ref()
                .unwrap()
                .lines
                .join(" ")
                .contains("4–4  d")
        );
        assert!(app.handle_a2a_key(KeyCode::Enter, keys));
        assert!(app.inline_view_state.is_none());
        assert_eq!(app.input, "Send via A2A to agent beta: ");
        assert!(!app.handle_a2a_key(KeyCode::Enter, keys));
    }
    #[test]
    fn a2a_cards_failed_discovery_and_escape_do_not_edit_input() {
        let mut app = super::super::tests::create_test_app();
        assert!(!app.handle_a2a_command("/agents"));
        let (tx, rx) = oneshot::channel();
        let deck = Deck {
            selected: 0,
            cards: vec![Card {
                alias: "offline".into(),
                state: State::Loading(rx),
            }],
        };
        app.inline_view_state = Some(deck.view());
        app.a2a_cards = Some(deck);
        assert!(!app.poll_a2a_cards());
        drop(tx);
        assert!(app.poll_a2a_cards());
        assert!(app.inline_view_state.as_ref().unwrap().lines[0].contains("Unavailable"));
        assert!(app.handle_a2a_key(KeyCode::Esc, KeyModifiers::NONE));
        assert!(app.inline_view_state.is_none());
        assert!(app.input.is_empty());
    }
}
