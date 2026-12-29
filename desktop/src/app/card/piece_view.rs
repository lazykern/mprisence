//! The pieces of a line, and the form for the one chosen.

use egui::{Id, Key, Modifiers, RichText, Role, Ui, Vec2, WidgetInfo};

use super::lines;
use super::pieces::{self, At, Op, Piece, When};
use super::text::{probe, stored};
use super::{Editor, Picker, Step, Target};
use crate::bidi::reorder_for_display;
use crate::controls::{self, Field};
use crate::theme::{self, SPACE_4};

const SEPARATORS: [&str; 8] = [", ", " - ", " · ", " | ", ": ", " by ", " (", ")"];

/// Spaces would not show otherwise.
fn visible(text: &str) -> String {
    text.replace(' ', "␣").replace('\n', "↵")
}

impl Editor<'_> {
    fn condition_words(&self, w: &When) -> String {
        let label = lines::value_label(&w.value).unwrap_or(&w.value);
        let player = matches!(w.value.as_str(), "player" | "player_id");
        if player && w.op == Op::Is {
            let name = if w.text.is_empty() {
                "one player".to_string()
            } else if w.value == "player_id" {
                self.player_name(&w.text)
            } else {
                w.text.clone()
            };
            return format!("Only for {name}");
        }
        if w.value == "anitomy" {
            return if w.op == Op::Exists {
                "For video files".into()
            } else {
                "Except video files".into()
            };
        }
        let label = label.to_lowercase();
        match w.op {
            Op::Exists => format!("With {label}"),
            Op::Missing => format!("Without {label}"),
            Op::Is => format!("If {label} is “{}”", w.text),
            Op::Regex => format!("If {label} fits “{}”", w.text),
            Op::Contains | Op::IContains => format!("If {label} contains “{}”", w.text),
        }
    }

    /// The words on a piece and what a screen reader says.
    fn chip_words(&self, piece: &Piece) -> (String, String) {
        let label = |name: &str| lines::value_label(name).unwrap_or(name).to_string();
        match piece {
            Piece::Text(s) => (visible(s), format!("Text: {s}")),
            Piece::Separator(s) => (visible(s), format!("Separator: {s}")),
            Piece::Value { name, .. } => (label(name), format!("Value: {}", label(name))),
            Piece::List { name, .. } => (label(name).to_string(), format!("List: {}", label(name))),
            Piece::When(w) => {
                let words = self.condition_words(w);
                (words.clone(), words)
            }
        }
    }

    fn chip(&mut self, ui: &mut Ui, piece: &Piece, at: &At) {
        let p = self.rows.p;
        let (words, name) = self.chip_words(piece);
        let chosen = self.card.chosen.as_ref() == Some(at);
        let empty = words.is_empty();
        let shown = if empty { "Empty".to_string() } else { words };
        let fill = match piece {
            _ if chosen => p.sel,
            Piece::Value { .. } | Piece::List { .. } => p.sel.gamma_multiply(0.6),
            _ => p.fill,
        };
        let stroke = if chosen {
            p.ac
        } else {
            egui::Color32::TRANSPARENT
        };
        let button = egui::Button::new(
            RichText::new(reorder_for_display(&shown).as_ref())
                .font(theme::font_regular(14.0))
                .color(if empty { p.dim } else { p.ink }),
        )
        .fill(fill)
        .stroke(egui::Stroke::new(1.0, stroke))
        .truncate()
        .min_size(Vec2::new(24.0, 26.0));
        let response = ui.add(button);
        response.widget_info(|| WidgetInfo::selected(Role::Button, true, chosen, &name));
        controls::named(ui, &response, &name);
        if response.has_focus() {
            theme::draw_focus_ring(ui, response.rect, 4.0, &p);
        }
        if response.clicked() {
            self.card.chosen = (!chosen).then(|| at.clone());
            self.card.picker = None;
        }
    }

    fn width_of(&self, ui: &Ui, pieces: &[Piece]) -> f32 {
        pieces
            .iter()
            .map(|piece| {
                let (words, _) = self.chip_words(piece);
                let font = theme::font_regular(14.0);
                let galley = ui
                    .painter()
                    .layout_no_wrap(words, font, egui::Color32::BLACK);
                let own = galley.size().x.max(32.0) + 16.0 + SPACE_4;
                match piece {
                    Piece::When(w) => {
                        let other = w.otherwise.as_ref().map(|o| self.width_of(ui, o) + 70.0);
                        own + self.width_of(ui, &w.then) + other.unwrap_or_default() + 14.0
                    }
                    _ => own,
                }
            })
            .sum()
    }

    fn chips(&mut self, ui: &mut Ui, pieces: &[Piece], prefix: &[usize]) {
        let p = self.rows.p;
        for (i, piece) in pieces.iter().enumerate() {
            let mut at = prefix.to_vec();
            at.push(i);
            let width = self.width_of(ui, std::slice::from_ref(piece));
            let started = ui.cursor().left() > ui.max_rect().left() + 1.0;
            if started && width > ui.available_size_before_wrap().x {
                ui.end_row();
            }
            let Piece::When(w) = piece else {
                self.chip(ui, piece, &at);
                continue;
            };
            let room = ui.max_rect().width() - 14.0;
            egui::Frame::new()
                .stroke(egui::Stroke::new(1.0, p.line))
                .corner_radius(egui::CornerRadius::same(4))
                .inner_margin(egui::Margin::symmetric(5, 3))
                .show(ui, |ui| {
                    ui.set_max_width((width - 14.0).min(room));
                    ui.horizontal_wrapped(|ui| {
                        self.chip(ui, piece, &at);
                        let mut then = at.clone();
                        then.push(0);
                        self.chips(ui, &w.then, &then);
                        if let Some(otherwise) = &w.otherwise {
                            ui.label(RichText::new("otherwise").color(p.dim));
                            let mut other = at.clone();
                            other.push(1);
                            self.chips(ui, otherwise, &other);
                        }
                    });
                });
        }
    }

    /// Takes the changed pieces. Picked things are saved at once, typed text and
    /// anything with a mistake stays a draft.
    fn edit(&mut self, target: &Target, list: Vec<Piece>, typed: bool) {
        let text = pieces::write(&list);
        self.card.pieces = Some((target.clone(), text.clone(), list));
        let whole = self.whole(target.0);
        if typed || self.card.problem(&text).is_some() || self.card.conflicted(&whole, target) {
            let held = stored(&whole, target);
            self.card.set_draft(target, text, held);
            if let Some(draft) = self.card.drafts.get_mut(target).filter(|_| typed) {
                draft.typed = true;
            }
        } else {
            self.save(target, &text);
        }
    }

    fn add(&mut self, target: &Target, mut list: Vec<Piece>, piece: Piece) {
        let chosen = self.card.chosen.clone();
        self.card.chosen = Some(pieces::add(&mut list, chosen.as_deref(), piece));
        self.edit(target, list, false);
    }

    pub(super) fn pieces(&mut self, ui: &mut Ui, target: &Target) {
        let p = self.rows.p;
        let whole = self.whole(target.0);
        let text = self.card.text_of(&whole, target);
        let cached = self
            .card
            .pieces
            .as_ref()
            .filter(|(t, source, _)| t == target && *source == text)
            .map(|(_, _, list)| list.clone());
        let Some(list) = cached.or_else(|| pieces::pieces(&text)) else {
            let said = if self.card.problem(&text).is_some() {
                "This line has a mistake. Fix it in Code first."
            } else {
                "Pieces cannot show this line."
            };
            controls::hint(ui, said, &p);
            if self.button(ui, "Open in Code", "Open in Code", true) {
                self.card.steps.insert(target.clone(), Step::Code);
            }
            self.samples(ui, target);
            return;
        };
        self.card.pieces = Some((target.clone(), text.clone(), list.clone()));
        if self
            .card
            .chosen
            .as_ref()
            .is_some_and(|at| pieces::get(&list, at).is_none())
        {
            self.card.chosen = None;
        }
        let writable = !self.rows.readonly();
        egui::Frame::new()
            .fill(p.field)
            .stroke(egui::Stroke::new(1.0, p.edge))
            .corner_radius(egui::CornerRadius::same(4))
            .inner_margin(egui::Margin::same(7))
            .show(ui, |ui| {
                ui.set_width(ui.available_width());
                ui.horizontal_wrapped(|ui| {
                    ui.spacing_mut().item_spacing = Vec2::splat(SPACE_4);
                    if list.is_empty() {
                        controls::hint(ui, "Add a value to start", &p);
                    }
                    self.chips(ui, &list, &[]);
                });
            });
        ui.add_space(SPACE_4);
        let mut added = None;
        ui.horizontal_wrapped(|ui| {
            ui.spacing_mut().item_spacing = Vec2::splat(SPACE_4);
            for label in ["Value", "Text", "Separator", "Condition"] {
                let name = format!("Add {}", label.to_lowercase());
                if controls::button(ui, &format!("+ {label}"), &name, writable, &p) {
                    added = Some(label);
                }
            }
        });
        match added {
            Some("Value") => {
                self.card.picker = Some(Picker::Add);
                self.card.query.clear();
            }
            Some(kind) => {
                self.card.picker = None;
                let piece = match kind {
                    "Text" => Piece::Text("text".into()),
                    "Separator" => Piece::Separator(", ".into()),
                    _ => Piece::When(When {
                        op: Op::Exists,
                        value: "album".into(),
                        text: String::new(),
                        then: vec![pieces::value_piece("album")],
                        otherwise: None,
                        guarded: false,
                    }),
                };
                self.add(target, list.clone(), piece);
                return;
            }
            None => {}
        }
        ui.add_space(SPACE_4);
        if let Some(picker) = self.card.picker {
            self.find_field(ui, "Find a value");
            if self.button(ui, "Close", "Close the value list", true) {
                self.card.picker = None;
            }
            if let Some(name) = self.value_list(ui, writable) {
                self.picked(target, list.clone(), picker, name);
                return;
            }
        } else if let Some(at) = self.card.chosen.clone() {
            self.piece_form(ui, target, list.clone(), &at);
        }
        self.leave_typing(ui, target);
        let whole = self.whole(target.0);
        let now = self.card.text_of(&whole, target);
        self.message(ui, target, &now);
        self.samples(ui, target);
    }

    fn picked(&mut self, target: &Target, mut list: Vec<Piece>, picker: Picker, name: &str) {
        self.card.picker = None;
        let piece = pieces::value_piece(name);
        if picker == Picker::Add {
            self.add(target, list, piece);
            return;
        }
        let Some(at) = self.card.chosen.clone() else {
            return;
        };
        // A condition that only guarded the old value now guards the new one.
        let old = match pieces::get(&list, &at) {
            Some(Piece::Value { name, .. } | Piece::List { name, .. }) => name.clone(),
            _ => return,
        };
        if at.len() > 2 {
            let up = &at[..at.len() - 2];
            if let Some((above, i)) = pieces::list(&mut list, up) {
                if let Some(Piece::When(w)) = above.get_mut(i) {
                    if w.op == Op::Exists && w.value == old {
                        w.value = name.to_string();
                    }
                }
            }
        }
        if let Some((siblings, i)) = pieces::list(&mut list, &at) {
            siblings[i] = piece;
        }
        self.edit(target, list, false);
    }

    /// Typed text is saved when the field is left.
    fn leave_typing(&mut self, ui: &Ui, target: &Target) {
        let left = std::mem::take(&mut self.card.left_field);
        ui.input_mut(|i| i.consume_key(Modifiers::NONE, Key::Escape));
        if let Some(draft) = self.card.drafts.get_mut(target) {
            draft.typed &= !self.card.escaped;
        }
        // Only text typed into a piece is saved by leaving its field.
        let typed = self.card.drafts.get(target).is_some_and(|d| d.typed);
        if !left || !typed || self.rows.readonly() {
            return;
        }
        let whole = self.whole(target.0);
        if !self.card.dirty(&whole, target) || self.card.conflicted(&whole, target) {
            return;
        }
        let text = self.card.text_of(&whole, target);
        if self.card.problem(&text).is_none() {
            self.save(target, &text);
        }
    }

    fn typed(&mut self, ui: &mut Ui, name: &str, text: &mut String) -> bool {
        let edited = Field {
            id: Id::unique("card_piece_text"),
            name,
            hint: "",
            width: ui.available_width().min(380.0),
            enabled: !self.rows.readonly(),
            password: false,
            lines: 1,
        }
        .show(ui, text);
        // Leaving reports for more than one frame, so Escape is remembered.
        if edited.response.gained_focus() {
            self.card.escaped = false;
        }
        self.card.escaped |= edited.escaped;
        self.card.left_field |= edited.response.lost_focus() && !self.card.escaped;
        edited.changed
    }

    fn piece_form(&mut self, ui: &mut Ui, target: &Target, mut list: Vec<Piece>, at: &At) {
        let p = self.rows.p;
        let writable = !self.rows.readonly();
        let Some(piece) = pieces::get(&list, at).cloned() else {
            return;
        };
        let title = match &piece {
            Piece::Text(_) => "Text".to_string(),
            Piece::Separator(_) => "Separator".to_string(),
            Piece::When(_) => "Condition".to_string(),
            Piece::Value { name, .. } => lines::value_label(name).unwrap_or(name).to_string(),
            Piece::List { name, .. } => lines::value_label(name).unwrap_or(name).to_string(),
        };
        let (place, count) = match pieces::list(&mut list, at) {
            Some((siblings, i)) => (i, siblings.len()),
            None => return,
        };
        let mut moved = None;
        let mut removed = false;
        self.heading(ui, &title);
        ui.horizontal_wrapped(|ui| {
            if controls::button(ui, "‹", "Move earlier", writable && place > 0, &p) {
                moved = Some(place - 1);
            }
            let later = writable && place + 1 < count;
            if controls::button(ui, "›", "Move later", later, &p) {
                moved = Some(place + 1);
            }
            removed = controls::button(ui, "Remove", "Remove this piece", writable, &p);
        });
        if let Some(to) = moved {
            if let Some((siblings, i)) = pieces::list(&mut list, at) {
                siblings.swap(i, to);
            }
            if let Some(last) = self.card.chosen.as_mut().and_then(|c| c.last_mut()) {
                *last = to;
            }
            self.edit(target, list, false);
            return;
        }
        if removed {
            if let Some((siblings, i)) = pieces::list(&mut list, at) {
                siblings.remove(i);
            }
            self.card.chosen = None;
            self.edit(target, list, false);
            return;
        }
        match piece {
            Piece::Text(text) | Piece::Separator(text) => {
                let separator = matches!(pieces::get(&list, at), Some(Piece::Separator(_)));
                if separator {
                    controls::hint(ui, "Shows only with something on both sides.", &p);
                }
                let mut text = text;
                let typed = self.typed(ui, &title, &mut text);
                let mut chosen = None;
                let common = &SEPARATORS[..if separator { 6 } else { SEPARATORS.len() }];
                ui.horizontal_wrapped(|ui| {
                    ui.spacing_mut().item_spacing = Vec2::splat(SPACE_4);
                    for s in common {
                        let name = format!("Use {s}");
                        if controls::button(ui, &visible(s), &name, writable, &p) {
                            chosen = Some(s.to_string());
                        }
                    }
                });
                let picked = chosen.is_some();
                if typed || picked {
                    let text = chosen.unwrap_or(text);
                    if let Some((siblings, i)) = pieces::list(&mut list, at) {
                        siblings[i] = if separator {
                            Piece::Separator(text)
                        } else {
                            Piece::Text(text)
                        };
                    }
                    self.edit(target, list, !picked);
                }
            }
            Piece::Value { name, .. } => self.value_form(ui, target, list, at, &name),
            Piece::List { name, between } => {
                controls::hint(ui, "Text between them", &p);
                let mut between = between;
                if self.typed(ui, "Text between them", &mut between) {
                    if let Some((siblings, i)) = pieces::list(&mut list, at) {
                        siblings[i] = Piece::List { name, between };
                    }
                    self.edit(target, list, true);
                }
            }
            Piece::When(when) => self.condition_form(ui, target, list, at, when),
        }
    }

    fn value_form(
        &mut self,
        ui: &mut Ui,
        target: &Target,
        mut list: Vec<Piece>,
        at: &At,
        name: &str,
    ) {
        let p = self.rows.p;
        let writable = !self.rows.readonly();
        let now = match self.card.preview.text(&probe(name)) {
            Some("") => "missing on this track".to_string(),
            Some(value) => reorder_for_display(value).into_owned(),
            None => String::new(),
        };
        controls::hint(ui, &format!("Now: {now}"), &p);
        if self.button(ui, "Change value", "Change value", writable) {
            self.card.picker = Some(Picker::Change);
            self.card.query.clear();
        }
        let (&place, above) = at.split_last().expect("a chosen piece has a place");
        let guard = above
            .split_last()
            .filter(|(branch, _)| **branch == 0)
            .map(|(_, up)| up.to_vec())
            .filter(|up| {
                matches!(
                    pieces::get(&list, up),
                    Some(Piece::When(w))
                        if w.op == Op::Exists && w.value == name && w.otherwise.is_none()
                )
            });
        let after_separator = place > 0
            && pieces::list(&mut list, at)
                .is_some_and(|(s, i)| matches!(s.get(i - 1), Some(Piece::Separator(_))));
        if lines::always_there(name) || (guard.is_none() && after_separator) {
            return;
        }
        let label = "When missing, leave out the text before it too";
        if !controls::check(ui, guard.is_some(), writable, label, Some(label), &p) {
            return;
        }
        match guard {
            Some(up) => {
                let Some((outer, j)) = pieces::list(&mut list, &up) else {
                    return;
                };
                let Piece::When(w) = outer.remove(j) else {
                    return;
                };
                outer.splice(j..j, w.then);
                let mut to = up;
                *to.last_mut().expect("a chosen piece has a place") = j + place;
                self.card.chosen = Some(to);
            }
            None => {
                let Some((siblings, i)) = pieces::list(&mut list, at) else {
                    return;
                };
                let with_text = i > 0 && matches!(siblings[i - 1], Piece::Text(_));
                let from = i - usize::from(with_text);
                let then: Vec<Piece> = siblings.drain(from..=i).collect();
                let inner = then.len() - 1;
                siblings.insert(
                    from,
                    Piece::When(When {
                        op: Op::Exists,
                        value: name.to_string(),
                        text: String::new(),
                        then,
                        otherwise: None,
                        guarded: false,
                    }),
                );
                let mut to = above.to_vec();
                to.extend([from, 0, inner]);
                self.card.chosen = Some(to);
            }
        }
        self.edit(target, list, false);
    }

    fn condition_form(
        &mut self,
        ui: &mut Ui,
        target: &Target,
        mut list: Vec<Piece>,
        at: &At,
        mut when: When,
    ) {
        let p = self.rows.p;
        let writable = !self.rows.readonly();
        let player = matches!(when.value.as_str(), "player" | "player_id");
        let mut values = vec![("anitomy", "Video file details")];
        for (_, group) in lines::VALUES {
            values.extend(group.iter().filter(|(v, _)| *v != "player" || player));
        }
        if when.value == "player_id" {
            values.push(("player_id", "Player"));
        }
        let ops: Vec<Op> = Op::ALL
            .into_iter()
            .filter(|op| {
                !op.compares() || (lines::is_text(&when.value) && !player) || *op == when.op
            })
            .collect();
        let labels: Vec<&str> = values.iter().map(|(_, label)| *label).collect();
        let op_labels: Vec<&str> = ops.iter().map(|op| op.label()).collect();
        let mut changed = false;
        let mut typed = false;
        ui.horizontal_wrapped(|ui| {
            let selected = values.iter().position(|(v, _)| *v == when.value);
            let id = Id::unique("card_condition_value");
            if let Some(i) = controls::choice(ui, id, "Value", &labels, selected, writable, &p) {
                when.value = values[i].0.to_string();
                changed = true;
            }
            let selected = ops.iter().position(|op| *op == when.op);
            let id = Id::unique("card_condition_op");
            if let Some(i) =
                controls::choice(ui, id, "Condition", &op_labels, selected, writable, &p)
            {
                when.op = ops[i];
                changed = true;
            }
        });
        if changed && when.op.compares() && !lines::is_text(&when.value) {
            when.op = Op::Exists;
        }
        if player && when.op == Op::Is {
            let mut ids: Vec<(String, String)> = self
                .rows
                .snapshot
                .players
                .iter()
                .map(|r| {
                    let value = if when.value == "player_id" {
                        r.id.clone()
                    } else {
                        r.name.clone()
                    };
                    (value, r.name.clone())
                })
                .collect();
            if !ids.iter().any(|(value, _)| *value == when.text) {
                ids.insert(0, (when.text.clone(), when.text.clone()));
            }
            let labels: Vec<&str> = ids.iter().map(|(_, name)| name.as_str()).collect();
            let selected = ids.iter().position(|(value, _)| *value == when.text);
            let id = Id::unique("card_condition_player");
            if let Some(i) = controls::choice(ui, id, "Player", &labels, selected, writable, &p) {
                when.text = ids[i].0.clone();
                changed = true;
            }
        } else if when.op.compares() {
            typed = self.typed(ui, "Text to compare", &mut when.text);
        }
        let mut otherwise = when.otherwise.is_some();
        let label = "Show something else otherwise";
        if controls::check(ui, otherwise, writable, label, Some(label), &p) {
            otherwise = !otherwise;
            when.otherwise = otherwise.then(|| vec![pieces::value_piece("title")]);
            changed = true;
        }
        let label = "Remove the condition, keep its pieces";
        if self.button(ui, label, label, writable) {
            if let Some((siblings, i)) = pieces::list(&mut list, at) {
                siblings.splice(i..=i, when.then);
            }
            self.card.chosen = None;
            self.edit(target, list, false);
            return;
        }
        if changed || typed {
            if let Some((siblings, i)) = pieces::list(&mut list, at) {
                siblings[i] = Piece::When(when);
            }
            self.edit(target, list, typed);
        }
    }
}
