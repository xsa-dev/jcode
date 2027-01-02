//! Local peer directory. Discovery is user-initiated, never part of a render tick.
use super::App;
use crate::tui::InlineViewState;
use crossterm::event::{KeyCode, KeyModifiers};
use serde_json::Value;
use std::time::{Duration, SystemTime};
use tokio::sync::oneshot;
use unicode_width::UnicodeWidthChar;

const PICKER: &str = "A2A · Compare";
const TITLE: &str = "A2A · Agents";

pub(super) struct Deck {
    session: String,
    compact: bool,
    cards: Vec<Card>,
    selected: usize,
}
struct Card {
    alias: String,
    state: State,
    cached: Option<Details>,
}
enum State {
    Idle,
    Loading(oneshot::Receiver<Details>),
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
    fn draft_prefix(&self, input: &str) -> (usize, String) {
        const PREFIX: &str = "Send via A2A to agent ";
        // Retarget a previous selection without nesting delegation prompts.
        let old_len = input
            .strip_prefix(PREFIX)
            .and_then(|s| s.split_once(": "))
            .filter(|(old, _)| self.cards.iter().any(|c| c.alias == *old))
            .map_or(0, |(_, body)| input.len() - body.len());
        (
            old_len,
            format!("{PREFIX}{}: ", self.cards[self.selected].alias),
        )
    }

    fn compact_lines(&self) -> Vec<String> {
        // Inline views have seven content rows, including the key hints.
        let start = self
            .selected
            .saturating_sub(2)
            .min(self.cards.len().saturating_sub(6));
        let mut lines = Vec::new();
        for (index, card) in self.cards.iter().enumerate().skip(start).take(6) {
            let marker = if index == self.selected { "›" } else { " " };
            let status = match card.state {
                State::Idle if card.cached.is_some() => "",
                State::Idle => "Not checked",
                State::Loading(_) => "Checking…",
                State::Failed => "Unavailable",
            };
            let mut row = format!("{marker} {}  {status}", card.alias);
            if let Some(info) = &card.cached {
                if !status.is_empty() {
                    row.push_str(" · cached: ");
                }
                if info.skills.is_empty() {
                    row.push_str("No skills");
                } else {
                    row.push_str(&info.skills[..info.skills.len().min(3)].join(", "));
                    if info.skills.len() > 3 {
                        row.push_str(" …");
                    }
                }
            }
            lines.push(row);
        }
        lines.push("↑↓ agent  R refresh  F6 card  Enter draft  Esc".into());
        lines
    }

    fn card_lines(&self) -> Vec<String> {
        let card = &self.cards[self.selected];
        let status = match (&card.state, &card.cached) {
            (State::Idle, None) => "○ Not checked".into(),
            (State::Loading(_), _) => "◌ Checking…".into(),
            (State::Idle, Some(info)) => format!(
                "● Checked at {}",
                chrono::DateTime::<chrono::Local>::from(info.checked).format("%H:%M:%S")
            ),
            (State::Failed, _) => "× Unavailable".into(),
        };
        let mut lines = vec![format!("{}   {}", card.alias, status)];
        if let Some(info) = &card.cached {
            if !matches!(card.state, State::Idle) {
                lines[0].push_str(" · cached");
            }
            lines.extend(info.summary.iter().filter(|s| !s.is_empty()).cloned());
            if !info.skills.is_empty() {
                let end = (info.first + 3).min(info.skills.len());
                lines.push(format!(
                    "{}–{}  {}",
                    info.first + 1,
                    end,
                    info.skills[info.first..end].join(", ")
                ));
                if info.skills.len() > 3 {
                    lines.push("Tab · more skills".into());
                }
            }
        } else if matches!(card.state, State::Failed) {
            lines.push("Check endpoint and credentials. R · retry".into());
        }
        lines.push("←→ agent  R refresh  F6 compare  Enter draft  Esc".into());
        lines
    }

    fn view(&self) -> InlineViewState {
        InlineViewState {
            title: if self.compact { PICKER } else { TITLE }.into(),
            status: Some(format!("{}/{}", self.selected + 1, self.cards.len())),
            lines: if self.compact {
                self.compact_lines()
            } else {
                self.card_lines()
            },
        }
    }
}

impl App {
    pub(super) fn handle_a2a_command(&mut self, text: &str) -> bool {
        let mut words = text.split_whitespace();
        if words.next() != Some("/a2a") {
            return false;
        }
        self.open_a2a(words.next(), words.next().is_some(), false);
        true
    }

    fn open_a2a(&mut self, alias: Option<&str>, extra: bool, compact: bool) {
        if super::commands_dispatch::ssh_local_action_blocked(self, "A2A") {
            return;
        }

        let aliases = match crate::tool::list_a2a_peers() {
            Ok(v) if !v.is_empty() => v,
            result => {
                self.set_status_notice(if result.is_ok() {
                    "No agents: configure agents in ~/.jcode/a2a.json"
                } else {
                    "Could not read a2a.json"
                });
                return;
            }
        };
        let selected = aliases
            .iter()
            .position(|a| alias.is_none_or(|name| a == name));
        let Some(selected) = selected.filter(|_| !extra) else {
            self.set_status_notice("/a2a [alias] · choose a registered agent");
            return;
        };
        self.show_a2a(aliases, selected, compact);
    }

    fn a2a_session(&self) -> &str {
        self.remote_session_id
            .as_deref()
            .unwrap_or(&self.session.id)
    }

    fn show_a2a(&mut self, aliases: Vec<String>, selected: usize, compact: bool) {
        let session = self.a2a_session().to_owned();
        let mut previous = std::collections::HashMap::new();
        if let Some(deck) = self.a2a_cards.take().filter(|d| d.session == session) {
            for card in deck.cards {
                previous.insert(card.alias.clone(), card);
            }
        }
        let cards = aliases
            .into_iter()
            .map(|alias| {
                previous.remove(&alias).unwrap_or(Card {
                    alias,
                    state: State::Idle,
                    cached: None,
                })
            })
            .collect();
        let deck = Deck {
            session,
            compact,
            cards,
            selected,
        };
        self.inline_interactive_state = None;
        self.inline_view_state = Some(deck.view());
        self.a2a_cards = Some(deck);
    }

    fn deck_is_active(&mut self) -> bool {
        let visible = self
            .inline_view_state
            .as_ref()
            .is_some_and(|v| matches!(v.title.as_str(), TITLE | PICKER));
        let Some(deck) = &self.a2a_cards else {
            return false;
        };
        if deck.session != self.a2a_session() {
            self.a2a_cards = None;
            if visible {
                self.inline_view_state = None;
            }
            return false;
        }
        visible && self.inline_interactive_state.is_none()
    }

    pub(super) fn poll_a2a_cards(&mut self) -> bool {
        if !self.deck_is_active() {
            return false;
        }
        let Some(deck) = self.a2a_cards.as_mut() else {
            return false;
        };
        let mut changed = false;
        for card in &mut deck.cards {
            let State::Loading(rx) = &mut card.state else {
                continue;
            };
            card.state = match rx.try_recv() {
                Ok(info) => {
                    card.cached = Some(info);
                    State::Idle
                }
                Err(oneshot::error::TryRecvError::Empty) => continue,
                Err(_) => State::Failed,
            };
            changed = true;
        }
        if changed {
            self.inline_view_state = Some(deck.view());
        }
        changed
    }
    pub(super) fn handle_a2a_key(&mut self, code: KeyCode, modifiers: KeyModifiers) -> bool {
        let toggle = code == KeyCode::F(6) && modifiers.is_empty();
        if self.inline_interactive_state.is_some() {
            return false;
        }
        if !self.deck_is_active() {
            if toggle {
                self.open_a2a(None, false, true);
            }
            return toggle;
        }
        if modifiers.intersects(KeyModifiers::CONTROL | KeyModifiers::ALT) {
            return code == KeyCode::Enter;
        }
        let Some(deck) = self.a2a_cards.as_mut() else {
            return false;
        };
        let count = deck.cards.len();
        match code {
            KeyCode::F(6) => deck.compact = !deck.compact,
            KeyCode::Left | KeyCode::Up => deck.selected = (deck.selected + count - 1) % count,
            KeyCode::Right | KeyCode::Down => deck.selected = (deck.selected + 1) % count,
            KeyCode::Tab if deck.compact => deck.compact = false,
            KeyCode::Tab => {
                if let Some(info) = &mut deck.cards[deck.selected].cached {
                    info.first = if info.first + 3 < info.skills.len() {
                        info.first + 3
                    } else {
                        0
                    };
                }
            }
            KeyCode::Char('r' | 'R') => deck.cards[deck.selected].refresh(),
            _ => {
                if code == KeyCode::Enter {
                    let (old_len, prefix) = deck.draft_prefix(&self.input);
                    self.remember_input_undo_state();
                    self.input.replace_range(..old_len, &prefix);
                    self.cursor_pos = prefix.len() + self.cursor_pos.saturating_sub(old_len);
                    self.reset_tab_completion();
                }
                self.inline_view_state = None;
                return matches!(code, KeyCode::Enter | KeyCode::Esc);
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
    fn a2a_compare_tracks_background_results_and_keeps_last_good_skills() {
        let mut app = super::super::tests::create_test_app();
        let aliases = || (0..8).map(|i| format!("peer{i}")).collect();
        app.show_a2a(aliases(), 0, true);
        let (tx, rx) = oneshot::channel();
        app.a2a_cards.as_mut().unwrap().cards[0].state = State::Loading(rx);
        app.handle_key(KeyCode::Down, KeyModifiers::NONE).unwrap();
        let info = details(&json!({"name":"ignore", "skills":[{"name":"search"},{"name":"cite"},{"name":"index"},{"name":"hidden"}]})).unwrap();
        assert!(tx.send(info).is_ok());
        assert!(app.poll_a2a_cards());
        let rows = &app.inline_view_state.as_ref().unwrap().lines;
        assert_eq!(rows[0], "  peer0  search, cite, index …");
        assert_eq!(rows[1], "› peer1  Not checked");
        let (tx, rx) = oneshot::channel();
        app.a2a_cards.as_mut().unwrap().cards[0].state = State::Loading(rx);
        drop(tx);
        assert!(app.poll_a2a_cards());
        app.handle_key(KeyCode::Esc, KeyModifiers::NONE).unwrap();
        app.show_a2a(aliases(), 0, true);
        assert!(
            app.inline_view_state.as_ref().unwrap().lines[0]
                .contains("Unavailable · cached: search")
        );
        app.handle_key(KeyCode::Up, KeyModifiers::NONE).unwrap();
        assert!(app.inline_view_state.as_ref().unwrap().lines[5].starts_with("› peer7"));
        app.remote_session_id = Some("another".into());
        app.show_a2a(aliases(), 0, true);
        assert_eq!(
            app.inline_view_state.as_ref().unwrap().lines[0],
            "› peer0  Not checked"
        );
    }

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
            session: app.a2a_session().into(),
            compact: false,
            selected: 0,
            cards: vec![
                Card {
                    alias: "alpha".into(),
                    cached: None,
                    state: State::Idle,
                },
                Card {
                    alias: "beta".into(),
                    cached: Some(info),
                    state: State::Idle,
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
            session: app.a2a_session().into(),
            compact: false,
            selected: 0,
            cards: vec![Card {
                alias: "offline".into(),
                cached: None,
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
