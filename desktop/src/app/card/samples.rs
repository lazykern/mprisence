//! A text on a few other kinds of track, rendered by the engine the service uses.

use egui::accesskit::Role;
use egui::text::LayoutJob;
use egui::{Pos2, Sense, Ui, Vec2, WidgetInfo};
use mprisence::anitomy::Anitomy;
use mprisence::metadata::MediaMetadata;
use mprisence::template::{render_preview_lines, sample_context_for_player, RenderContext};

use super::shown::LONG;
use super::text::{normalized, section};
use super::{CardEditor, Editor, Target};
use crate::bidi::reorder_for_display;
use crate::controls;
use crate::theme::{self, Palette, SPACE_8};

fn some(text: &str) -> Option<String> {
    Some(text.to_string())
}

fn track(title: &str, artists: &[&str], seconds: u64) -> MediaMetadata {
    let artists: Vec<String> = artists.iter().map(|a| a.to_string()).collect();
    MediaMetadata {
        title: some(title),
        artist_display: (!artists.is_empty()).then(|| artists.join(", ")),
        artists,
        duration_secs: Some(seconds),
        duration_display: some(&format!("{}:{:02}", seconds / 60, seconds % 60)),
        ..Default::default()
    }
}

fn tracks() -> [(&'static str, MediaMetadata); 5] {
    let mut song = track("夜に駆ける", &["YOASOBI"], 261);
    song.album = some("THE BOOK");
    song.album_artists = vec!["YOASOBI".to_string()];
    song.album_artist_display = some("YOASOBI");
    song.year = some("2021");
    song.genres = vec!["J-Pop".to_string()];
    song.genre_display = some("J-Pop");
    song.track_number = Some(8);
    song.track_total = Some(9);
    song.track_display = some("8/9");
    let file = "[SubsPlease] Sousou no Frieren - 28 (1080p) [5E8E3F1C].mkv";
    let mut video = track(file, &[], 1420);
    video.url = some("file:///home/you/Videos/Frieren/28.mkv");
    video.title = some(file);
    let mut radio = track("Late Junction: ambient from Okinawa to Oslo", &[], 0);
    radio.duration_secs = None;
    radio.duration_display = None;
    radio.url = some("https://www.nts.live/1");
    let mut long = track(
        "Piano Concerto No. 2 in C minor, Op. 18: III. Allegro scherzando (Live from the Royal Albert Hall, London, with an introduction by the conductor, 2019 Remaster)",
        &["Anna Fedorova", "Nordwestdeutsche Philharmonie"],
        731,
    );
    long.album = some("Rachmaninoff: Piano Concerto No. 2");
    long.year = some("2019");
    long.genres = vec!["Classical".to_string()];
    long.genre_display = some("Classical");
    [
        ("Song", song),
        ("Video file", video),
        ("Stream", radio),
        ("Long title", long),
        ("Few details", track("track_07", &[], 203)),
    ]
}

fn context(player_id: &str, player: &str, mut metadata: MediaMetadata) -> RenderContext {
    let mut context = sample_context_for_player(Some(player_id).filter(|p| !p.is_empty()));
    context.player = player.to_string();
    // A video's file name is read when there is no file to read it from.
    if metadata.url.as_deref().is_some_and(|u| u.ends_with(".mkv")) {
        let url = metadata.url.take();
        context.anitomy = Anitomy::from_metadata(&metadata);
        metadata.url = url;
    } else {
        context.anitomy = Anitomy::from_metadata(&metadata);
    }
    context.metadata = metadata;
    context
}

/// A line's text on one of the other tracks.
pub(super) fn render(index: usize, player_id: &str, player: &str, text: String) -> Option<String> {
    let (_, metadata) = tracks().into_iter().nth(index).unwrap_or_else(|| {
        let [first, ..] = tracks();
        first
    });
    let context = context(player_id, player, metadata);
    render_preview_lines(std::slice::from_ref(&text), &context)
        .remove(0)
        .text
}

pub(super) fn label(index: usize) -> &'static str {
    tracks()[index].0
}

impl CardEditor {
    /// The rows under "With other tracks". One of them shows on the card when clicked.
    pub(super) fn draw_samples(
        &mut self,
        ui: &mut Ui,
        width: f32,
        whole: &str,
        target: &Target,
        p: &Palette,
    ) {
        let text = self.text_of(whole, target);
        if self.problem(&text).is_some() {
            return;
        }
        let Some(panel) = self.open.clone() else {
            return;
        };
        let gap = std::mem::take(&mut ui.spacing_mut().item_spacing.y);
        ui.add_space(SPACE_8);
        section(ui, "With other tracks", p);
        let now = if self.preview.live {
            "Playing now"
        } else {
            "Example"
        };
        let shown = self.preview.text(&text).map(str::to_owned);
        let others = tracks().map(|(label, metadata)| {
            let context = context(&panel.player_id, &panel.player_name, metadata);
            let line = render_preview_lines(std::slice::from_ref(&text), &context).remove(0);
            (label, line.text)
        });
        for (i, (label, result)) in std::iter::once((now, shown)).chain(others).enumerate() {
            let index = i.checked_sub(1);
            let long = result
                .as_ref()
                .is_some_and(|t| t.encode_utf16().count() > 128);
            let said = match result {
                None => "Not finished".to_string(),
                Some(t) if t.trim().is_empty() => "Empty".to_string(),
                Some(t) => normalized(&t),
            };
            if row(ui, width, label, &said, long, self.sample == index, p) {
                self.sample = index;
                ui.ctx().request_repaint();
            }
        }
        ui.spacing_mut().item_spacing.y = gap;
    }
}

fn row(
    ui: &mut Ui,
    width: f32,
    label: &str,
    said: &str,
    long: bool,
    chosen: bool,
    p: &Palette,
) -> bool {
    const LABEL: f32 = 102.0;
    let galley = |ui: &Ui, text: &str, size, color, room: f32, rows| {
        let mut job = LayoutJob::simple(
            reorder_for_display(text).into_owned(),
            theme::font_regular(size),
            color,
            room,
        );
        job.wrap.max_rows = rows;
        job.wrap.break_anywhere = rows == 1;
        ui.fonts_mut(|f| f.layout_job(job))
    };
    let room = (width - LABEL).max(0.0);
    let name = galley(ui, label, 13.0, p.dim, LABEL - SPACE_8, 1);
    let value = galley(ui, said, 14.0, p.ink, room, 1);
    let note = long.then(|| galley(ui, LONG, 13.0, p.dim, room, 3));
    let height = value.size().y + note.as_ref().map_or(0.0, |n| n.size().y) + 6.0;
    let (rect, response) = ui.allocate_exact_size(Vec2::new(width, height), Sense::click());
    response.widget_info(|| WidgetInfo::selected(Role::Button, true, chosen, label));
    controls::named(ui, &response, &format!("{label}: {said}"));
    let bar = rect.expand2(Vec2::new(SPACE_8, 0.0));
    if chosen {
        ui.painter().rect_filled(bar, 4.0, p.fill);
    } else if response.hovered() {
        ui.painter().rect_filled(bar, 4.0, p.hov);
    }
    if response.has_focus() {
        theme::draw_focus_ring(ui, bar, 4.0, p);
    }
    let top = rect.top() + 3.0;
    let left = rect.left();
    let below = top + value.size().y;
    ui.painter().galley(Pos2::new(left, top), name, p.dim);
    ui.painter()
        .galley(Pos2::new(rect.left() + LABEL, top), value, p.ink);
    if let Some(note) = note {
        ui.painter()
            .galley(Pos2::new(rect.left() + LABEL, below), note, p.dim);
    }
    response.on_hover_text(said).clicked()
}

impl Editor<'_> {
    pub(super) fn samples(&mut self, ui: &mut Ui, target: &Target) {
        self.card.samples = Some(target.clone());
        if !self.card.beside {
            let whole = self.whole(target.0);
            let width = ui.available_width();
            let p = self.rows.p;
            self.card.draw_samples(ui, width, &whole, target, &p);
        }
    }
}
