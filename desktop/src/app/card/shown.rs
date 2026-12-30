//! What the card shows while lines are being edited, and asking for it.

use egui::{Ui, Vec2};

use super::lines::{self, Line};
use super::samples;
use super::text::{normalized, pattern_probes, stored};
use super::{Part, Target};
use crate::app::view::View;
use crate::controls;
use crate::model::{ActivityInfo, UiAction};
use crate::store::Change;
use crate::theme::{Palette, SPACE_4};

pub(super) const LONG: &str = "Shortened to 128 characters, the most Discord takes.";

/// The words under each line of the card.
#[derive(Debug, Default)]
pub(in crate::app) struct Notes([Vec<&'static str>; 3]);

impl Notes {
    pub(in crate::app) fn of(&self, part: Part) -> &[&'static str] {
        match part {
            Part::First => &self.0[0],
            Part::Second => &self.0[1],
            Part::Third => &self.0[2],
            _ => &[],
        }
    }
}

impl View {
    /// The player the previews are rendered for.
    pub(super) fn preview_player(&self) -> String {
        if let Some(panel) = &self.card.open {
            return panel.player_id.clone();
        }
        let activities = self.snapshot.state.as_ref().map(|s| &s.activities);
        let chosen = activities.and_then(|list| {
            list.iter()
                .find(|a| Some(&a.player_id) == self.selected_player.as_ref())
                .or_else(|| list.first())
        });
        chosen.map(|a| a.player_id.clone()).unwrap_or_default()
    }

    /// The line as the file holds it, counting a write on its way.
    pub(super) fn configured(&self, line: Line) -> Option<String> {
        let settings = self.snapshot.settings.as_ref()?;
        let value = self.forms.value(settings, &line.path());
        value.as_str().map(str::to_owned)
    }

    pub(in crate::app) fn request_preview(&mut self, actions: &mut Vec<UiAction>) {
        if self.snapshot.settings.is_none() {
            return;
        }
        self.drop_saved_drafts();
        self.save_checked_picture(actions);
        let player = self.preview_player();
        let mut sources = Vec::new();
        for line in Line::ALL {
            let Some(whole) = self.configured(line) else {
                continue;
            };
            sources.push(self.card.with_drafts(line, &whole));
            if let Some(target) = self.card.edited(line, &whole) {
                sources.extend(self.card.text_sources(line, &whole, &target));
            }
            sources.extend(pattern_probes(&whole));
            sources.push(whole);
        }
        for draft in self.card.drafts.values() {
            sources.extend(pattern_probes(&draft.text));
            sources.push(draft.text.clone());
        }
        let state = self.snapshot.state.as_ref();
        let track = state
            .and_then(|s| s.activities.iter().find(|a| a.player_id == player))
            .map(|a| {
                let mut a = a.clone();
                a.position_ms = None;
                a.discord_status = None;
                format!("{a:?}")
            })
            .unwrap_or_default();
        let title = self.snapshot.players.iter().find(|r| r.id == player);
        let track = format!(
            "{track}{:?}{:?}",
            self.snapshot.connection,
            title.map(|r| (&r.title, &r.state))
        );
        if let Some(action) = self.card.preview.want(&player, track, sources) {
            actions.push(UiAction::Card(action));
        }
    }

    /// A link that passed its check is written, even with its panel left.
    fn save_checked_picture(&mut self, actions: &mut Vec<UiAction>) {
        let left = self.card.open.is_none();
        let Some(picture) = self.card.picture.clone() else {
            return;
        };
        if left && !picture.checking && !picture.accepted {
            self.card.picture = None;
            if let Some(error) = picture.error {
                let said = format!("Picture link not saved. {error}");
                self.snapshot.status_message = Some(said);
            }
            return;
        }
        if !picture.accepted {
            return;
        }
        if let Some(why) = self.blocked() {
            if left {
                self.snapshot.status_message = Some(format!("Picture link not saved. {why}"));
            }
            if let Some(picture) = self.card.picture.as_mut() {
                picture.accepted = false;
            }
            return;
        }
        self.card.picture = None;
        let Some(settings) = self.snapshot.settings.as_ref() else {
            return;
        };
        let change = Change::set(&picture.path, picture.text.trim().to_string());
        let said = "Player icon changed";
        actions.push(self.forms.submit(settings, vec![change], said, true));
    }

    /// A draft goes once the file holds the same text.
    fn drop_saved_drafts(&mut self) {
        let Some(settings) = self.snapshot.settings.as_ref() else {
            return;
        };
        let forms = &self.forms;
        self.card.settle_drafts(forms);
        if self.snapshot.config.unreadable() {
            return;
        }
        self.card.drafts.retain(|target, draft| {
            let path = target.0.path();
            let held = settings.current(&path);
            forms.is_sending(&path)
                || draft.text != stored(held.as_str().unwrap_or_default(), target)
        });
    }

    fn publishes(&self, player: &str) -> bool {
        self.snapshot
            .state
            .as_ref()
            .is_some_and(|s| s.activities.iter().any(|a| a.player_id == player))
    }

    pub(in crate::app) fn example_shown(&self, player: &str) -> bool {
        self.card.open.is_some() && !self.publishes(player)
    }

    /// The card of a panel whose player sends nothing.
    pub(in crate::app) fn example_activity(&self) -> Option<ActivityInfo> {
        let panel = self
            .card
            .open
            .as_ref()
            .filter(|p| !p.player_id.is_empty())?;
        Some(ActivityInfo {
            player_id: panel.player_id.clone(),
            player_name: panel.player_name.clone(),
            activity_type: "listening".to_string(),
            playback_state: "playing".to_string(),
            ..Default::default()
        })
    }

    /// The sent lines, or the unsaved ones where there are any.
    pub(in crate::app) fn card_shown(&self, act: &ActivityInfo) -> (ActivityInfo, Notes) {
        let mut shown = act.clone();
        let mut notes = Notes::default();
        let example = self.example_shown(&act.player_id);
        let lines = [
            (Line::First, &mut shown.details),
            (Line::Second, &mut shown.state),
            (Line::Third, &mut shown.large_text),
        ];
        for (i, (line, field)) in lines.into_iter().enumerate() {
            let Some(whole) = self.configured(line) else {
                continue;
            };
            let drafted = self.card.with_drafts(line, &whole);
            // Only the text that applies to this player counts as unsaved here.
            let unsaved = effective(&drafted, &act.player_id) != effective(&whole, &act.player_id);
            let source = if unsaved { &drafted } else { &whole };
            let sampled = self.card.sample.and_then(|index| {
                samples::render(index, &act.player_id, &act.player_name, source.clone())
            });
            let rendered = sampled
                .as_deref()
                .or_else(|| self.card.preview.text(source));
            if unsaved {
                notes.0[i].push("Not saved");
            }
            if let Some(text) = rendered {
                if unsaved || example || sampled.is_some() {
                    *field = normalized(text);
                }
                if text.encode_utf16().count() > 128 {
                    notes.0[i].push(LONG);
                }
            }
        }
        // What Discord draws: nothing for a blank line, and no break after the words.
        for text in [&mut shown.details, &mut shown.state, &mut shown.large_text] {
            *text = normalized(text).trim_end().replace(['\r', '\n'], " ");
        }
        (shown, notes)
    }

    /// What the card says it shows when it is not what is being sent.
    pub(in crate::app) fn example_label(&self, player: &str) -> Option<String> {
        match self.card.sample {
            Some(index) => Some(format!("Example: {}", samples::label(index))),
            None => self.example_shown(player).then(|| "Example".to_string()),
        }
    }

    /// Unsaved lines that have no place on the card.
    pub(in crate::app) fn draw_unsaved(
        &mut self,
        ui: &mut Ui,
        width: f32,
        act: &ActivityInfo,
        p: &Palette,
    ) {
        let hidden: Vec<Target> = self
            .card
            .drafts
            .keys()
            .filter(|target| {
                let Some(whole) = self.configured(target.0) else {
                    return false;
                };
                let applies = match &target.1 {
                    Some(player) => *player == act.player_id,
                    None => lines::unjoin(&whole).own_line(&act.player_id).is_none(),
                };
                let on_card = match target.0 {
                    Line::First => !act.details.is_empty(),
                    Line::Second => !act.state.is_empty(),
                    Line::Third => !act.large_text.is_empty(),
                    Line::Icon => false,
                };
                self.card.dirty(&whole, target) && !(applies && on_card)
            })
            .cloned()
            .collect();
        if hidden.is_empty() {
            return;
        }
        ui.add_space(SPACE_4);
        ui.horizontal_wrapped(|ui| {
            ui.set_max_width(width);
            ui.spacing_mut().item_spacing = Vec2::splat(SPACE_4);
            controls::hint(ui, "Not saved", p);
            for target in hidden {
                let label = target.0.label();
                let part = Part::of(target.0);
                let name = format!("Open the unsaved {}", label.to_lowercase());
                if controls::button(ui, label, &name, true, p) {
                    let player = target.1.clone().unwrap_or_else(|| act.player_id.clone());
                    let shown_as = self
                        .snapshot
                        .players
                        .iter()
                        .find(|r| r.id == player)
                        .map_or(act.player_name.clone(), |r| r.name.clone());
                    self.card.open(part, &player, &shown_as);
                    self.card.every = Some(target.1.is_none());
                }
            }
        });
    }
}

/// The text of a line that is used for one player.
fn effective(whole: &str, player: &str) -> String {
    let split = lines::unjoin(whole);
    let own = split.own_line(player).map(str::to_owned);
    own.unwrap_or(split.base)
}
