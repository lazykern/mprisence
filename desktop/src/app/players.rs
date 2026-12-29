//! The Players page. It holds only its heading so far.

use egui::Ui;

use crate::theme::{self, Palette};

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Action {}

#[derive(Debug, Default)]
pub struct PlayersPage {}

impl PlayersPage {
    pub fn show(&mut self, ui: &mut Ui, p: &Palette) -> Vec<Action> {
        theme::heading(ui, "Players", p);
        Vec::new()
    }
}
