//! A text line: ready-made choices, pieces and code.

use egui::{
    text::{CCursor, CCursorRange, LayoutJob, TextFormat},
    Id, RichText, Role, Sense, TextEdit, Ui, Vec2, WidgetInfo,
};

use super::drafts::{self, Draft, GivenUp};
use super::lines::{self, Line, Split};
use super::template::{self, Mistake};
use super::{Editor, Panel, Step, Target};
use crate::bidi::reorder_for_display;
use crate::controls;
use crate::model::UiAction;
use crate::store::{Change, Settings};
use crate::theme::{self, Palette, SPACE_12, SPACE_16, SPACE_4, SPACE_8};

const TWO_COLUMNS: f32 = 480.0;
const VIDEO_LABEL: &str = "Use show and episode for video files";
const ANITOMY: &str = "anitomy is what mprisence reads from the name of a video file.";

pub(super) fn normalized(text: &str) -> String {
    mprisence::presence::normalize_discord_text(text)
}

pub(super) fn probe(name: &str) -> String {
    lines::insertion(name)
}

fn regex_probe(pattern: &str) -> String {
    format!(
        "{{{{#if (regex_is_match pattern={} on=\"\")}}}}{{{{/if}}}}",
        lines::quote(pattern)
    )
}

/// What has to be rendered to find a regular expression that is not valid.
pub(super) fn pattern_probes(text: &str) -> Vec<String> {
    let nodes = template::parse(text).unwrap_or_default();
    template::patterns(&nodes)
        .iter()
        .map(|(p, _)| regex_probe(p))
        .collect()
}

/// What stands in the way of saving a text.
pub(super) struct Problem {
    pub message: String,
    /// Line and character, counted from one.
    pub at: Option<(usize, usize)>,
    pub fix: Option<(String, String)>,
}

fn position(text: &str, at: usize) -> (usize, usize) {
    let before = &text[..at.min(text.len())];
    let line = before.matches('\n').count() + 1;
    let column = before.rsplit('\n').next().unwrap_or("").chars().count() + 1;
    (line, column)
}

fn offset(text: &str, (line, column): (usize, usize)) -> usize {
    let start: usize = text
        .split_inclusive('\n')
        .take(line.saturating_sub(1))
        .map(str::len)
        .sum();
    let rest = &text[start..];
    start
        + rest
            .char_indices()
            .nth(column.saturating_sub(1))
            .map_or(rest.len(), |(i, _)| i)
}

/// The engine's reason without its drawing of the line.
fn engine_reason(error: &str) -> String {
    let reason = match error.split_once("= reason: ") {
        Some((_, reason)) => reason,
        None => match error.split_once(": ") {
            Some((_, reason)) => reason,
            None => error,
        },
    };
    let reason = reason.lines().next().unwrap_or(reason).trim();
    if reason.starts_with("invalid handlebars syntax") {
        "This cannot be read".to_string()
    } else if error.contains("regex") {
        "The regular expression is not valid".to_string()
    } else if let Some(helper) = missing_param(reason) {
        format!("{helper} needs a value")
    } else {
        reason.trim_end_matches('.').to_string()
    }
}

/// The helper the engine says was given too little.
fn missing_param(reason: &str) -> Option<&str> {
    let (helper, rest) = reason
        .strip_prefix("Helper/Decorator ")?
        .split_once(" param ")?;
    rest.contains("not found").then_some(helper)
}

impl super::CardEditor {
    pub(super) fn whole(rows_value: &serde_json::Value) -> String {
        rows_value.as_str().unwrap_or_default().to_string()
    }

    /// The draft of this target, or what the file holds for it.
    pub(super) fn text_of(&self, whole: &str, target: &Target) -> String {
        self.drafts
            .get(target)
            .map(|d| d.text.clone())
            .unwrap_or_else(|| stored(whole, target))
    }

    /// The text the open panel edits for this line.
    pub(super) fn edited(&self, line: Line, whole: &str) -> Option<Target> {
        let panel = self.open.as_ref()?;
        if panel.part != super::Part::of(line) {
            return None;
        }
        let split = lines::unjoin(whole);
        let own = split.own_line(&panel.player_id).is_some();
        if self.every_line(&panel.player_id, own) {
            return Some((line, None));
        }
        own.then(|| (line, Some(panel.player_id.clone())))
    }

    fn every_line(&self, player: &str, own: bool) -> bool {
        player.is_empty() || self.every.unwrap_or(!own)
    }

    pub(super) fn dirty(&self, whole: &str, target: &Target) -> bool {
        self.drafts
            .get(target)
            .is_some_and(|d| d.text != stored(whole, target))
    }

    /// The line with every draft of it put in.
    pub(super) fn with_drafts(&self, line: Line, whole: &str) -> String {
        self.drafts.iter().filter(|((l, _), _)| *l == line).fold(
            whole.to_string(),
            |whole, (target, draft)| match &target.1 {
                Some(player) if lines::unjoin(&whole).own_line(player).is_none() => whole,
                _ => compose(&whole, target, &draft.text),
            },
        )
    }

    pub(super) fn problem(&self, text: &str) -> Option<Problem> {
        let from = |m: Mistake| Problem {
            message: m.message,
            at: Some(position(text, m.at)),
            fix: m.fix,
        };
        let engine = self.preview.get(text).filter(|r| r.error.is_some());
        let nodes = match template::parse(text) {
            Ok(nodes) => nodes,
            // The engine has the last word on whether it can be read.
            Err(mistake) if self.preview.get(text).is_none_or(|r| r.error.is_some()) => {
                return Some(from(mistake))
            }
            Err(_) => return None,
        };
        if let Some(found) = template::unknown_helper(text, &nodes) {
            return Some(from(found));
        }
        for (pattern, at) in template::patterns(&nodes) {
            let failed = self.preview.get(&regex_probe(&pattern));
            if failed.is_some_and(|r| r.error.is_some()) {
                return Some(Problem {
                    message: "The regular expression is not valid".into(),
                    at: Some(position(text, at)),
                    fix: None,
                });
            }
        }
        engine.map(|r| Problem {
            message: engine_reason(r.error.as_deref().unwrap_or_default()),
            at: r.line.zip(r.column),
            fix: None,
        })
    }

    /// Whether the engine has seen the text and nothing is wrong with it.
    pub(super) fn can_save(&self, text: &str) -> bool {
        self.preview.get(text).is_some() && self.problem(text).is_none()
    }

    /// What a panel needs rendered for the text it edits.
    pub(super) fn text_sources(&self, line: Line, whole: &str, target: &Target) -> Vec<String> {
        let text = self.text_of(whole, target);
        let mut out = vec![compose(whole, target, &text)];
        out.extend(pattern_probes(&text));
        let (_, rest) = line.split_video(&text);
        out.extend([rest, text]);
        out.extend(line.presets().iter().map(|p| p.text.to_string()));
        for (_, values) in lines::VALUES {
            out.extend(values.iter().map(|(name, _)| probe(name)));
        }
        out
    }
}

/// A last backslash or `{` would run into a tag put after the text.
fn ends_in_escape(text: &str) -> bool {
    text.ends_with(['\\', '{'])
}

/// Whether the line around `text` would stop it from being read.
pub(super) fn cut_off(whole: &str, target: &Target, text: &str) -> bool {
    ends_in_escape(text) && compose(whole, target, text) != text
}

pub(super) fn stored(whole: &str, (_, player): &Target) -> String {
    let split = lines::unjoin(whole);
    match player {
        Some(player) => split.own_line(player).unwrap_or_default().to_string(),
        None => split.base,
    }
}

/// The whole line with `text` as the part for this target.
pub(super) fn compose(whole: &str, (_, player): &Target, text: &str) -> String {
    let mut split = lines::unjoin(whole);
    if split.by_hand && player.is_none() {
        return text.to_string();
    }
    split.set(player.as_deref(), text.to_string());
    split.join()
}

impl Editor<'_> {
    fn p(&self) -> Palette {
        self.rows.p
    }

    pub(super) fn settings(&self) -> Option<&Settings> {
        self.rows.snapshot.settings.as_ref()
    }

    pub(super) fn whole(&self, line: Line) -> String {
        self.settings()
            .map(|s| super::CardEditor::whole(&self.rows.forms.value(s, &line.path())))
            .unwrap_or_default()
    }

    fn write(&mut self, changes: Vec<(Line, String)>, said: String) -> Option<u64> {
        let wrote: Vec<_> = changes
            .iter()
            .map(|(line, text)| (*line, self.whole(*line), text.clone()))
            .collect();
        let settings = self.rows.snapshot.settings.as_ref()?;
        let changes = changes
            .into_iter()
            .map(|(line, text)| Change::set(&line.path(), text))
            .collect();
        let action = self.rows.forms.submit(settings, changes, said, true);
        let ticket = match action {
            UiAction::Write { ticket, .. } => Some(ticket),
            _ => None,
        };
        self.rows.actions.push(action);
        self.card.wrote = ticket.map(|t| (t, wrote));
        ticket
    }

    /// Writes `text` for the target. The draft stays until the file has it.
    pub(super) fn save(&mut self, target: &Target, text: &str) {
        if self.rows.readonly() || cut_off(&self.whole(target.0), target, text) {
            return;
        }
        let whole = self.whole(target.0);
        let held = stored(&whole, target);
        let lost = self.card.drafts.get(target).cloned();
        let lost = lost.filter(|d| d.text != text && d.text != held);
        let draft = Draft {
            text: text.to_string(),
            base: held,
            typed: false,
        };
        self.card.drafts.insert(target.clone(), draft);
        let said = format!("{} changed", target.0.label());
        let Some(ticket) = self.write(vec![(target.0, compose(&whole, target, text))], said) else {
            return;
        };
        self.card
            .sent
            .push((ticket, target.clone(), text.to_string()));
        if let Some(lost) = lost {
            let given_up = GivenUp {
                target: target.clone(),
                draft: lost,
                left: Some(text.to_string()),
            };
            self.card.given_up = Some((ticket, vec![given_up]));
        }
    }

    /// The first heading of a panel.
    pub(super) fn heading(&self, ui: &mut Ui, text: &str) {
        section(ui, text, &self.rows.p);
    }

    pub(super) fn next_heading(&self, ui: &mut Ui, text: &str) {
        ui.add_space(SPACE_16);
        section(ui, text, &self.rows.p);
    }

    pub(super) fn button(&self, ui: &mut Ui, label: &str, name: &str, enabled: bool) -> bool {
        controls::button(ui, label, name, enabled, &self.rows.p)
    }

    /// Returns the option clicked, when it is not the one on.
    pub(super) fn segments(&self, ui: &mut Ui, options: &[(&str, bool)]) -> Option<usize> {
        let shown: Vec<_> = options
            .iter()
            .map(|(label, _)| reorder_for_display(label))
            .collect();
        let named: Vec<_> = shown
            .iter()
            .zip(options)
            .map(|(shown, (label, _))| (shown.as_ref(), *label))
            .collect();
        let on = options.iter().position(|(_, on)| *on)?;
        controls::segments(ui, &named, on, &self.p()).filter(|i| *i != on)
    }

    /// The scope choice, then the line for that scope.
    pub(super) fn line_panel(&mut self, ui: &mut Ui, line: Line, panel: &Panel) {
        let p = self.p();
        if self.settings().is_none() {
            controls::hint(ui, "Loading…", &p);
            return;
        }
        self.third_line_note(ui, line, panel);
        self.conflicts(ui, line);
        let whole = self.whole(line);
        let split = lines::unjoin(&whole);
        let player = panel.player_id.clone();
        let own = split.own_line(&player).is_some();
        let every = self.card.every_line(&player, own);
        let only = format!("Only {}", panel.player_name);
        if !player.is_empty() {
            if let Some(i) = self.segments(ui, &[(&only, !every), ("Every player", every)]) {
                self.card.every = Some(i == 1);
                self.card.leave_line();
                return;
            }
            ui.add_space(SPACE_4);
        }
        if every {
            let target = (line, None);
            if split.by_hand {
                controls::hint(
                    ui,
                    "This line has rules for single players, so it is shown as code.",
                    &p,
                );
                self.code(ui, &target);
                return;
            }
            self.own_lines_note(ui, line, &split);
            self.line_steps(ui, &target, false);
            return;
        }
        if split.by_hand {
            controls::hint(
                ui,
                &format!(
                    "The line for {} is part of the code under Every player.",
                    panel.player_name
                ),
                &p,
            );
            if self.button(ui, "Open the code", "Open the code", true) {
                self.card.every = Some(true);
            }
            return;
        }
        if !own {
            self.separate_line(ui, line, &player, &whole, &split.base);
            return;
        }
        self.line_steps(ui, &(line, Some(player)), true);
    }

    /// Offers one player its own line, unless the line it would copy cannot take it.
    fn separate_line(&mut self, ui: &mut Ui, line: Line, player: &str, whole: &str, base: &str) {
        let target = (line, Some(player.to_string()));
        let mistaken = self.card.problem(whole).is_some();
        let after = lines::unjoin(&compose(whole, &target, base));
        if mistaken
            || ends_in_escape(base)
            || after.own_line(player) != Some(base)
            || after.base != base
        {
            if mistaken {
                self.message(ui, &(line, None), whole);
            } else {
                let p = self.p();
                controls::hint(ui, "This line can only be split by hand in its code.", &p);
            }
            if self.button(ui, "Open the code", "Open the code", true) {
                self.card.every = Some(true);
                self.card.steps.insert((line, None), Step::Code);
            }
            return;
        }
        ui.horizontal_wrapped(|ui| {
            ui.label("Uses the line for every player");
            let label = "Write a separate line";
            let ok = !self.rows.readonly() && self.card.can_save(whole);
            if self.button(ui, label, label, ok) {
                self.card.every = Some(false);
                self.card.steps.insert(target.clone(), Step::ReadyMade);
                self.save(&target, base);
            }
        });
    }

    fn third_line_note(&self, ui: &mut Ui, line: Line, panel: &Panel) {
        let activity = self
            .rows
            .snapshot
            .state
            .as_ref()
            .and_then(|s| s.activities.iter().find(|a| a.player_id == panel.player_id))
            .map(|a| a.activity_type.to_lowercase());
        let Some(activity) = activity.filter(|a| line == Line::Third && a != "listening") else {
            return;
        };
        let lead = if activity == "watching" {
            "For videos".to_string()
        } else {
            format!("After “{}”", crate::model::activity_verb(&activity))
        };
        controls::hint(
            ui,
            &format!("{lead}, Discord shows this only when someone points at the cover."),
            &self.rows.p,
        );
        ui.add_space(SPACE_4);
    }

    fn remove_own(&mut self, target: &Target) {
        let mut split = lines::unjoin(&self.whole(target.0));
        if let Some(player) = &target.1 {
            split.remove(player);
        }
        let lost = self.card.drafts.remove(target);
        self.card.leave_line();
        let said = format!("{} changed", target.0.label());
        let ticket = self.write(vec![(target.0, split.join())], said);
        if let (Some(ticket), Some(lost)) = (ticket, lost) {
            let given_up = GivenUp {
                target: target.clone(),
                draft: lost,
                left: None,
            };
            self.card.given_up = Some((ticket, vec![given_up]));
        }
    }

    fn own_lines_note(&mut self, ui: &mut Ui, line: Line, split: &Split) {
        let mut names: Vec<String> = split
            .own
            .iter()
            .map(|(id, _)| self.player_name(id))
            .collect();
        let said = match names.len() {
            0 => return,
            1 => format!("{} has its own line.", names[0]),
            _ => {
                let last = names.pop().unwrap_or_default();
                format!("{} and {last} have their own lines.", names.join(", "))
            }
        };
        controls::hint(ui, &reorder_for_display(&said), &self.rows.p);
        // A closed player has no panel of its own to remove its line from.
        for (id, _) in &split.own {
            if self.publishes(id) {
                continue;
            }
            let label = format!("Remove the line for {}", self.player_name(id));
            let writable = !self.rows.readonly();
            if self.button(ui, &reorder_for_display(&label), &label, writable) {
                self.remove_own(&(line, Some(id.clone())));
            }
        }
        ui.add_space(SPACE_4);
    }

    fn publishes(&self, player: &str) -> bool {
        let state = self.rows.snapshot.state.as_ref();
        state.is_some_and(|s| s.activities.iter().any(|a| a.player_id == player))
    }

    pub(super) fn player_name(&self, id: &str) -> String {
        drafts::player_name(self.rows.snapshot, id)
    }

    /// Ready-made, Pieces and Code.
    pub(super) fn line_steps(&mut self, ui: &mut Ui, target: &Target, removable: bool) {
        let p = self.p();
        let whole = self.whole(target.0);
        let text = self.card.text_of(&whole, target);
        let bad = self.card.problem(&text).is_some();
        let step = *self.card.steps.entry(target.clone()).or_insert(if bad {
            Step::Code
        } else {
            Step::ReadyMade
        });
        let tabs = [
            ("Ready-made", step == Step::ReadyMade),
            ("Pieces", step == Step::Pieces),
            ("Code", step == Step::Code),
        ];
        if let Some(i) = self.segments(ui, &tabs) {
            let next = [Step::ReadyMade, Step::Pieces, Step::Code][i];
            self.card.steps.insert(target.clone(), next);
            self.card.leave_line();
            self.card.focus_code = next == Step::Code;
            return;
        }
        let dirty = self.card.dirty(&whole, target);
        let writable = !self.rows.readonly();
        if (step != Step::Code && dirty) || removable {
            ui.horizontal_wrapped(|ui| {
                if step != Step::Code && dirty {
                    controls::hint(ui, "Not saved", &p);
                    let ok = writable
                        && self.card.can_save(&text)
                        && !self.card.conflicted(&whole, target)
                        && !cut_off(&whole, target, &text);
                    if !bad && controls::primary(ui, "Save", "Save", ok, &p) {
                        self.save(target, &text);
                    }
                    if controls::button(ui, "Cancel", "Cancel", true, &p) {
                        self.card.drafts.remove(target);
                        self.card.leave_line();
                    }
                }
                if removable {
                    let label = "Use the line for every player";
                    if self.button(ui, label, label, writable) {
                        self.card.every = Some(false);
                        self.remove_own(target);
                    }
                }
            });
        }
        self.path_error(ui, target.0);
        ui.add_space(6.0);
        match step {
            Step::ReadyMade => self.ready_made(ui, target),
            Step::Pieces => self.pieces(ui, target),
            Step::Code => self.code(ui, target),
        }
    }

    fn path_error(&self, ui: &mut Ui, line: Line) {
        if let Some(error) = self.rows.forms.errors.get(&line.path()) {
            controls::error_line(ui, error, &self.rows.p);
        }
    }

    /// Why a preset has nothing to show on this track.
    fn lacks(&self, needs: &[&str]) -> Option<String> {
        let missing: Vec<&str> = needs
            .iter()
            .filter(|name| self.card.preview.text(&probe(name)) == Some(""))
            .map(|name| match *name {
                "artist_display" => "artist",
                "genre_display" => "genre",
                other => other,
            })
            .collect();
        (!missing.is_empty()).then(|| format!("No {} on this track", missing.join(" or ")))
    }

    fn shown(&self, source: &str) -> String {
        match self.card.preview.get(source) {
            None => String::new(),
            Some(r) => match &r.text {
                None => "Not finished".into(),
                Some(t) if t.trim().is_empty() => "Empty".into(),
                Some(t) => normalized(t).trim_end().replace(['\r', '\n'], " "),
            },
        }
    }

    fn ready_made(&mut self, ui: &mut Ui, target: &Target) {
        let line = target.0;
        let whole = self.whole(line);
        let text = self.card.text_of(&whole, target);
        let (video, rest) = line.split_video(&text);
        let chosen = line.presets().iter().position(|x| x.text == rest);
        let writable = !self.rows.readonly();
        ui.spacing_mut().item_spacing.y = 0.0;
        if chosen.is_none() {
            let shown = self.shown(&text);
            if self.option(ui, "Your own line", &shown, true, true) {
                let next = if super::pieces::pieces(&text).is_some() {
                    Step::Pieces
                } else {
                    Step::Code
                };
                self.card.steps.insert(target.clone(), next);
            }
        }
        for (i, preset) in line.presets().iter().enumerate() {
            let sample = self
                .lacks(preset.needs)
                .unwrap_or_else(|| self.shown(preset.text));
            if self.option(ui, preset.label, &sample, chosen == Some(i), writable) {
                let next = if video {
                    line.with_video(preset.text, true)
                } else {
                    preset.text.to_string()
                };
                self.save(target, &next);
            }
        }
        if line.has_video() {
            self.video_switch(ui, target, video);
        }
    }

    /// The switch covers the first and second line together.
    fn video_switch(&mut self, ui: &mut Ui, target: &Target, on: bool) {
        let p = self.p();
        ui.add_space(10.0);
        // The switch puts tags around both lines, which only sound ones can take.
        let mistaken = [Line::First, Line::Second].into_iter().find(|line| {
            let whole = self.whole(*line);
            let own = stored(&whole, &(*line, target.1.clone()));
            self.card.problem(&whole).is_some() || ends_in_escape(&own)
        });
        let writable = !self.rows.readonly() && mistaken.is_none();
        if controls::check(ui, on, writable, VIDEO_LABEL, Some(VIDEO_LABEL), &p) {
            let mut changes = Vec::new();
            let mut lost = Vec::new();
            for line in [Line::First, Line::Second] {
                let target = (line, target.1.clone());
                let whole = self.whole(line);
                let has_own = target
                    .1
                    .as_ref()
                    .is_none_or(|player| lines::unjoin(&whole).own_line(player).is_some());
                if !has_own || lines::unjoin(&whole).by_hand {
                    continue;
                }
                let next = line.with_video(&stored(&whole, &target), !on);
                let conflicted = self.card.conflicted(&whole, &target);
                if let Some(draft) = self.card.drafts.get_mut(&target) {
                    let before = draft.clone();
                    draft.text = line.with_video(&draft.text, !on);
                    lost.push(GivenUp {
                        target: target.clone(),
                        draft: before,
                        left: Some(draft.text.clone()),
                    });
                    if !conflicted {
                        draft.base.clone_from(&next);
                    }
                }
                changes.push((line, compose(&whole, &target, &next)));
            }
            if let Some(ticket) = self.write(changes, "Video lines changed".into()) {
                if !lost.is_empty() {
                    self.card.given_up = Some((ticket, lost));
                }
            }
        }
    }

    /// One radio row: the words and what they give on this track.
    pub(super) fn option(
        &self,
        ui: &mut Ui,
        label: &str,
        sample: &str,
        chosen: bool,
        enabled: bool,
    ) -> bool {
        let p = self.p();
        let sense = if enabled {
            Sense::click()
        } else {
            Sense::hover()
        };
        let width = ui.available_width();
        let (rect, response) = ui.allocate_exact_size(Vec2::new(width, 30.0), sense);
        let name = format!("{label}: {sample}");
        response.widget_info(|| WidgetInfo::selected(Role::RadioButton, enabled, chosen, label));
        controls::named(ui, &response, &name);
        if enabled && response.hovered() {
            ui.painter()
                .rect_filled(rect.expand2(Vec2::new(8.0, 0.0)), 4.0, p.fill);
        }
        let dot = egui::pos2(rect.left() + 8.0, rect.center().y);
        if chosen {
            ui.painter().circle_filled(dot, 8.0, p.ac);
            ui.painter().circle_filled(dot, 3.0, p.field);
        } else {
            ui.painter().circle_filled(dot, 8.0, p.field);
            ui.painter()
                .circle_stroke(dot, 7.5, egui::Stroke::new(1.0, p.edge));
        }
        let ink = if enabled { p.ink } else { p.dim };
        let narrow = ui.ctx().content_rect().width() <= 560.0;
        let label_width: f32 = if narrow { 122.0 } else { 160.0 };
        let put = |x: f32, room: f32, text: &str, color| {
            let mut job = LayoutJob::simple_singleline(
                reorder_for_display(text).into_owned(),
                theme::font_regular(14.0),
                color,
            );
            job.wrap.max_width = room;
            job.wrap.max_rows = 1;
            job.wrap.break_anywhere = true;
            let galley = ui.fonts_mut(|f| f.layout_job(job));
            let at = egui::pos2(x, rect.center().y - galley.size().y / 2.0);
            ui.painter().galley(at, galley, color);
        };
        let left = rect.left() + 26.0;
        put(left, label_width - 4.0, label, ink);
        let from = left + label_width + 10.0;
        put(from, (rect.right() - from).max(0.0), sample, p.dim);
        if response.has_focus() {
            theme::draw_focus_ring(ui, rect, 4.0, &p);
        }
        response.clicked()
    }

    fn code_id(target: &Target) -> Id {
        Id::unique(("card_code", target))
    }

    fn code(&mut self, ui: &mut Ui, target: &Target) {
        let p = self.p();
        let line = target.0;
        let whole = self.whole(line);
        let mut text = self.card.text_of(&whole, target);
        let writable = !self.rows.readonly();
        let problem = self.card.problem(&text);
        let mark = problem
            .as_ref()
            .and_then(|x| x.at)
            .map(|at| offset(&text, at));
        let mut layouter = |ui: &Ui, buffer: &dyn egui::TextBuffer, width: f32| {
            let mut job = highlight(buffer.as_str(), mark, &p);
            job.wrap.max_width = width;
            ui.fonts_mut(|f| f.layout_job(job))
        };
        let name = format!("{} code", line.label());
        let response = ui.add_enabled(
            writable,
            TextEdit::multiline(&mut text)
                .id(Self::code_id(target))
                .desired_rows(3)
                .desired_width(f32::INFINITY)
                .layouter(&mut layouter),
        );
        controls::named(ui, &response, &name);
        if std::mem::take(&mut self.card.focus_code) {
            response.request_focus();
        }
        if response.changed() {
            let held = stored(&whole, target);
            self.card.set_draft(target, text.clone(), held);
        }
        let whole = self.whole(line);
        let dirty = self.card.dirty(&whole, target);
        ui.add_space(SPACE_4);
        ui.horizontal(|ui| {
            ui.spacing_mut().item_spacing.x = SPACE_8;
            let ok = writable
                && dirty
                && self.card.can_save(&text)
                && !self.card.conflicted(&whole, target)
                && !cut_off(&whole, target, &text);
            if controls::primary(ui, "Save", "Save", ok, &p) {
                self.save(target, &text);
            }
            if controls::button(ui, "Cancel", "Cancel", writable && dirty, &p) {
                self.card.drafts.remove(target);
                self.card.leave_line();
            }
        });
        self.message(ui, target, &text);
        if text.contains("anitomy") {
            controls::hint(ui, ANITOMY, &p);
        }
        self.samples(ui, target);
        ui.add_space(SPACE_8);
        self.find_field(ui, "Find a value or helper to insert");
        if let Some(name) = self.value_list(ui, writable) {
            self.insert(ui, target, &probe(name));
        }
        if let Some(example) = self.help_list(ui, writable) {
            self.insert(ui, target, example);
        }
    }

    /// The mistake or the unknown name under a text, with its repair.
    pub(super) fn message(&mut self, ui: &mut Ui, target: &Target, text: &str) {
        let p = self.p();
        let writable = !self.rows.readonly();
        let (said, color, fix) = if let Some(problem) = self.card.problem(text) {
            let at = problem
                .at
                .map(|(line, column)| format!("Line {line}, character {column}: "))
                .unwrap_or_default();
            let said = format!("{at}{}. Fix it before saving.", problem.message);
            (said, p.bad, problem.fix)
        } else if cut_off(&self.whole(target.0), target, text) {
            let said = "This text cannot end with a backslash or {. Fix it before saving.";
            (said.to_string(), p.bad, None)
        } else {
            let Ok(nodes) = template::parse(text) else {
                return;
            };
            let unknown =
                template::unknown_names(&nodes, lines::known_names(), lines::video_names());
            let Some((name, in_video)) = unknown.into_iter().next() else {
                return;
            };
            let near = if in_video {
                template::near(&name, lines::video_names().iter().copied())
            } else {
                template::near(&name, lines::names_in_order())
            };
            let fix = near.map(|near| {
                let text = template::swap_name(text, &name, &near);
                (format!("Use {near}"), text)
            });
            let said = format!("There is no value called {name}, so it stays empty.");
            (said, p.ink, fix)
        };
        ui.add_space(SPACE_4);
        ui.add(
            egui::Label::new(
                RichText::new(said)
                    .font(theme::font_regular(13.0))
                    .color(color),
            )
            .wrap(),
        );
        if let Some((label, fixed)) = fix {
            if self.button(ui, &label, &label, writable) {
                let step = self.card.steps.get(target).copied();
                let whole = self.whole(target.0);
                let held = stored(&whole, target);
                self.card.set_draft(target, fixed.clone(), held);
                if step != Some(Step::Code) && !self.card.conflicted(&whole, target) {
                    self.save(target, &fixed);
                }
            }
        }
    }

    /// Puts text where the cursor is in the code.
    fn insert(&mut self, ui: &mut Ui, target: &Target, added: &str) {
        let id = Self::code_id(target);
        let whole = self.whole(target.0);
        let mut text = self.card.text_of(&whole, target);
        let mut state = TextEdit::load_state(ui.ctx(), id).unwrap_or_default();
        let length = text.chars().count();
        let [from, to] = state
            .cursor
            .char_range()
            .map(|r| {
                let mut ends = [r.primary.index.0, r.secondary.index.0];
                ends.sort_unstable();
                ends.map(|i| i.min(length))
            })
            .unwrap_or([length, length]);
        let byte = |i: usize| text.char_indices().nth(i).map_or(text.len(), |(b, _)| b);
        let range = byte(from)..byte(to);
        text.replace_range(range, added);
        let after = CCursor::new(from + added.chars().count());
        state.cursor.set_char_range(Some(CCursorRange::one(after)));
        state.store(ui.ctx(), id);
        let held = stored(&whole, target);
        self.card.set_draft(target, text, held);
        ui.memory_mut(|m| m.request_focus(id));
    }

    pub(super) fn find_field(&mut self, ui: &mut Ui, name: &str) {
        controls::Field {
            id: Id::unique(("card_find", name)),
            name,
            hint: name,
            width: ui.available_width(),
            enabled: true,
            password: false,
            lines: 1,
        }
        .show(ui, &mut self.card.query);
    }

    /// Every value, grouped, with what it holds now. Returns the one clicked.
    pub(super) fn value_list(&self, ui: &mut Ui, enabled: bool) -> Option<&'static str> {
        let p = self.p();
        let wanted = self.card.query.to_lowercase();
        let mut picked = None;
        let mut any = false;
        for (group, values) in lines::VALUES {
            let found: Vec<_> = values
                .iter()
                .filter(|(name, label)| {
                    format!("{name} {label} {group}")
                        .to_lowercase()
                        .contains(&wanted)
                })
                .collect();
            if found.is_empty() {
                continue;
            }
            any = true;
            ui.add_space(SPACE_8);
            section(ui, group, &p);
            let columns = if ui.available_width() >= TWO_COLUMNS {
                2
            } else {
                1
            };
            let each = found.len().div_ceil(columns);
            ui.columns(columns, |uis| {
                for (ui, part) in uis.iter_mut().zip(found.chunks(each)) {
                    for (name, label) in part {
                        let now = self.card.preview.text(&probe(name)).unwrap_or_default();
                        if row(ui, label, now, name, enabled, &p) {
                            picked = Some(*name);
                        }
                    }
                }
            });
        }
        if !any {
            controls::hint(ui, "No value matches.", &p);
        }
        picked
    }

    fn help_list(&self, ui: &mut Ui, enabled: bool) -> Option<&'static str> {
        let p = self.p();
        let wanted = self.card.query.to_lowercase();
        let found: Vec<_> = lines::HELP
            .iter()
            .filter(|(name, about, example)| {
                format!("{name} {about} {example}")
                    .to_lowercase()
                    .contains(&wanted)
            })
            .collect();
        if found.is_empty() {
            return None;
        }
        ui.add_space(SPACE_8);
        section(ui, "Helpers", &p);
        let mut picked = None;
        for (name, about, example) in found {
            controls::hint(ui, about, &p);
            let button = egui::Button::new(RichText::new(*example).monospace().size(12.0))
                .wrap()
                .min_size(Vec2::new(0.0, 24.0));
            let response = ui.add_enabled(enabled, button);
            controls::named(ui, &response, &format!("Insert {name}: {about}"));
            if response.clicked() {
                picked = Some(*example);
            }
            if *name == "with" {
                controls::hint(ui, ANITOMY, &p);
            }
            ui.add_space(SPACE_4);
        }
        ui.add_space(SPACE_12);
        picked
    }
}

/// A heading inside a panel.
pub(super) fn section(ui: &mut Ui, text: &str, p: &Palette) {
    let font = theme::font_semibold(ui.ctx(), 14.0);
    ui.label(
        RichText::new(reorder_for_display(text).as_ref())
            .font(font)
            .color(p.ink),
    );
}

/// A value's name on the left and what it holds on the right.
fn row(ui: &mut Ui, label: &str, now: &str, name: &str, enabled: bool, p: &Palette) -> bool {
    let sense = if enabled {
        Sense::click()
    } else {
        Sense::hover()
    };
    let width = ui.available_width();
    let (rect, response) = ui.allocate_exact_size(Vec2::new(width, 24.0), sense);
    response.widget_info(|| WidgetInfo::labeled(Role::Button, enabled, label));
    controls::named(ui, &response, &format!("Insert {label}"));
    let bar = rect.expand2(Vec2::new(6.0, 0.0));
    if enabled && response.hovered() {
        ui.painter().rect_filled(bar, 4.0, p.hov);
    }
    let split = rect.left() + width * 0.45;
    let put = |x: f32, room: f32, text: &str, color| {
        let mut job = LayoutJob::simple_singleline(
            reorder_for_display(text).into_owned(),
            theme::font_regular(13.0),
            color,
        );
        job.wrap.max_width = room;
        job.wrap.max_rows = 1;
        job.wrap.break_anywhere = true;
        let galley = ui.fonts_mut(|f| f.layout_job(job));
        let at = egui::pos2(x, rect.center().y - galley.size().y / 2.0);
        ui.painter().galley(at, galley, color);
    };
    let ink = if enabled { p.ink } else { p.dim };
    put(rect.left(), split - rect.left() - SPACE_8, label, ink);
    put(split, rect.right() - split, now, p.dim);
    if response.has_focus() {
        theme::draw_focus_ring(ui, bar, 4.0, p);
    }
    response.on_hover_text(name).clicked()
}

/// Colours the brackets and marks the mistake.
fn highlight(text: &str, mark: Option<usize>, p: &Palette) -> LayoutJob {
    let format = |color, background| TextFormat {
        font_id: egui::FontId::monospace(13.0),
        color,
        background,
        ..Default::default()
    };
    let clear = egui::Color32::TRANSPARENT;
    let mut spans: Vec<(std::ops::Range<usize>, egui::Color32)> = Vec::new();
    let mut at = 0;
    while let Some(found) = text[at..].find("{{") {
        let start = at + found;
        if start > at {
            spans.push((at..start, p.ink));
        }
        let end = text[start..]
            .find("}}")
            .map_or(text.len(), |e| start + e + 2);
        let end = end + usize::from(text[end..].starts_with('}'));
        let body = text[start..end].trim_start_matches('{');
        let block = body.starts_with(['#', '/']) || body.trim_start().starts_with("else");
        spans.push((start..end, if block { p.code_block } else { p.code_value }));
        at = end;
    }
    if at < text.len() {
        spans.push((at..text.len(), p.ink));
    }
    let marked = mark.map(|m| {
        let rest = &text[m.min(text.len())..];
        let first = rest.chars().next().map_or(0, char::len_utf8);
        let end = rest.find("}}").map_or(first, |e| e + 2);
        m..m + end
    });
    let mut job = LayoutJob::default();
    for (range, color) in spans {
        let mut cuts = vec![range.start, range.end];
        if let Some(m) = &marked {
            cuts.extend([m.start, m.end].iter().filter(|c| range.contains(c)));
        }
        cuts.sort_unstable();
        cuts.dedup();
        for part in cuts.windows(2) {
            let bad = marked.as_ref().is_some_and(|m| m.contains(&part[0]));
            let background = if bad { p.bad_bg } else { clear };
            job.append(&text[part[0]..part[1]], 0.0, format(color, background));
        }
    }
    job
}
