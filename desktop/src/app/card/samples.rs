//! A text on a few other kinds of track, rendered by the engine the service uses.

use egui::{RichText, Ui};
use mprisence::anitomy::Anitomy;
use mprisence::metadata::MediaMetadata;
use mprisence::template::{render_preview_lines, sample_context_for_player, RenderContext};

use super::text::normalized;
use super::{Editor, Target};
use crate::bidi::reorder_for_display;
use crate::theme::{self, SPACE_4};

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

impl Editor<'_> {
    pub(super) fn samples(&mut self, ui: &mut Ui, target: &Target) {
        let p = self.rows.p;
        let whole = self.whole(target.0);
        let text = self.card.text_of(&whole, target);
        if self.card.problem(&text).is_some() {
            return;
        }
        let Some(panel) = self.card.open.clone() else {
            return;
        };
        self.heading(ui, "With other tracks");
        let now = if self.card.preview.live {
            "Playing now"
        } else {
            "Example"
        };
        let shown = self.card.preview.text(&text).map(str::to_owned);
        let others = tracks().map(|(label, metadata)| {
            let context = context(&panel.player_id, &panel.player_name, metadata);
            let line = render_preview_lines(std::slice::from_ref(&text), &context).remove(0);
            (label, line.text)
        });
        for (label, result) in std::iter::once((now, shown)).chain(others) {
            let said = match result {
                None => "Not finished".to_string(),
                Some(t) if t.trim().is_empty() => "Empty".to_string(),
                Some(t) => normalized(&t),
            };
            ui.add(
                egui::Label::new(
                    RichText::new(label)
                        .font(theme::font_regular(13.0))
                        .color(p.dim),
                )
                .wrap(),
            );
            ui.add(
                egui::Label::new(
                    RichText::new(reorder_for_display(&said).as_ref())
                        .font(theme::font_regular(14.0))
                        .color(p.ink),
                )
                .truncate(),
            )
            .on_hover_text(said);
            ui.add_space(SPACE_4);
        }
    }
}
