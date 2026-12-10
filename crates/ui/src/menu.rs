//! NavBridge's own menu, in a car with a real CD changer, where the board's CD
//! changer menu cannot show: its NavBridge page as four tiles, and their
//! pages as the CD changer menu has them. The car's knob and keys move
//! through it, as keyboard.toml's and core.toml's up, down, left, right,
//! select and back.

use crate::input::KeyAction;
use navbridge_common::{ClientCommand, MenuChoice, PhonesSnapshot};

/// The home page's tiles, two by two, row by row.
const TILES: [&str; 4] = ["AA - CarPlay", "Wireless", "Pair phone", "Paired phones"];
const AA_CARPLAY: usize = 0;
const WIRELESS: usize = 1;
const PAIR_PHONE: usize = 2;
const PAIRED_PHONES: usize = 3;
/// The phones the list has room for, as on the CD changer menu.
const PHONE_ROWS: usize = 4;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub(crate) enum Page {
    #[default]
    Home,
    /// Enable, Password, Back.
    Wireless,
    /// The paired phones, then Back.
    Phones,
    /// Disconnect, Forget and Back, for the phone at this place in the list.
    Phone(usize),
}

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub(crate) struct Menu {
    pub(crate) page: Page,
    /// The tile or row selected.
    pub(crate) selected: usize,
    /// The password shows in full, until the Wireless page is left.
    pub(crate) password_shown: bool,
}

/// What a selection asks of the core or the screen.
#[derive(Debug)]
pub(crate) enum Outcome {
    /// For the core.
    Command(ClientCommand),
    /// AA - CarPlay: the phone's picture.
    Projection,
}

/// A page as the screen draws it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct View {
    /// The home page's tiles, else rows under a title.
    pub(crate) grid: bool,
    pub(crate) title: String,
    /// Each tile or row: its label, and its value, if any.
    pub(crate) items: Vec<(String, String)>,
    pub(crate) selected: usize,
}

impl Menu {
    fn rows(&self) -> usize {
        match self.page {
            Page::Home => TILES.len(),
            Page::Wireless | Page::Phone(_) => 3,
            Page::Phones => PHONE_ROWS + 1,
        }
    }

    fn open(&mut self, page: Page, selected: usize) {
        self.page = page;
        self.selected = selected;
        self.password_shown = false;
    }

    /// A key's press on the menu, and what it asks for.
    pub(crate) fn press(&mut self, key: KeyAction, phones: &PhonesSnapshot) -> Option<Outcome> {
        let rows = self.rows();
        match key {
            // On the tiles, up and down change row, left and right go
            // through all four, as the knob turns.
            KeyAction::Up | KeyAction::Down if self.page == Page::Home => self.selected ^= 2,
            KeyAction::Up | KeyAction::Left => self.selected = (self.selected + rows - 1) % rows,
            KeyAction::Down | KeyAction::Right => self.selected = (self.selected + 1) % rows,
            KeyAction::Back => self.back(),
            KeyAction::Select => return self.select(phones),
            _ => {}
        }
        None
    }

    fn back(&mut self) {
        match self.page {
            Page::Home => {}
            Page::Wireless => self.open(Page::Home, WIRELESS),
            Page::Phones => self.open(Page::Home, PAIRED_PHONES),
            Page::Phone(index) => self.open(Page::Phones, index),
        }
    }

    fn select(&mut self, phones: &PhonesSnapshot) -> Option<Outcome> {
        let choose = |choice| Some(Outcome::Command(ClientCommand::Choose { choice }));
        match (self.page, self.selected) {
            (Page::Home, AA_CARPLAY) => Some(Outcome::Projection),
            (Page::Home, WIRELESS) => {
                self.open(Page::Wireless, 0);
                None
            }
            (Page::Home, PAIR_PHONE) => choose(MenuChoice::Pairing(phones.pairing_left.is_none())),
            (Page::Home, _) => {
                self.open(Page::Phones, 0);
                Some(Outcome::Command(ClientCommand::ListPhones))
            }
            (Page::Wireless, 0) => choose(MenuChoice::Wireless(!phones.wireless)),
            (Page::Wireless, 1) => {
                self.password_shown = phones.password.is_some() && !self.password_shown;
                None
            }
            (Page::Phones, index) if index < phones.paired.len().min(PHONE_ROWS) => {
                self.open(Page::Phone(index), 0);
                None
            }
            // Either, then back to the list.
            (Page::Phone(index), row @ (0 | 1)) => {
                self.open(Page::Phones, index);
                choose(if row == 0 {
                    MenuChoice::Disconnect(index)
                } else {
                    MenuChoice::Forget(index)
                })
            }
            // Back, or a place in the list with no phone.
            (_, row) => {
                if row == self.rows() - 1 {
                    self.back();
                }
                None
            }
        }
    }

    /// The page as it shows now, with the core's latest values.
    pub(crate) fn view(&self, phones: &PhonesSnapshot) -> View {
        let item = |label: &str, value: &str| (label.to_string(), value.to_string());
        let back = item("Back", "");
        let (title, items) = match self.page {
            Page::Home => (
                String::new(),
                TILES
                    .iter()
                    .enumerate()
                    .map(|(tile, label)| {
                        let value = match (tile, phones.pairing_left) {
                            (PAIR_PHONE, Some(left)) => format!("{left} s"),
                            _ => String::new(),
                        };
                        item(label, &value)
                    })
                    .collect(),
            ),
            Page::Wireless => {
                let password = match &phones.password {
                    Some(password) if self.password_shown => password.as_str(),
                    Some(_) => "****",
                    None => "--",
                };
                (
                    "Wireless".into(),
                    vec![
                        item("Enable", if phones.wireless { "On" } else { "Off" }),
                        item("Password", password),
                        back,
                    ],
                )
            }
            Page::Phones => (
                "Paired phones".into(),
                (0..PHONE_ROWS)
                    .map(|index| item(phones.paired.get(index).map_or("--", String::as_str), ""))
                    .chain([back])
                    .collect(),
            ),
            Page::Phone(index) => (
                phones.paired.get(index).cloned().unwrap_or_default(),
                vec![item("Disconnect", ""), item("Forget", ""), back],
            ),
        };
        View {
            grid: self.page == Page::Home,
            title,
            items,
            selected: self.selected,
        }
    }
}
