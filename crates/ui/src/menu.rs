//! NavBridge's own menu, in a car with a real CD changer, where the board's CD
//! changer menu cannot show: its NavBridge page as four tiles, and their
//! pages as the CD changer menu has them. It opens from the splash, with its
//! Connections button. The car's knob and keys move through it, as
//! keyboard.toml's and core.toml's up, down, left, right, select and back.

use crate::input::KeyAction;
use navbridge_common::{ClientCommand, MenuChoice, PhoneId, PhonesSnapshot};

/// The home page's tiles, two by two, row by row.
const TILES: [&str; 4] = ["AA - CarPlay", "Pair phone", "Wireless", "Paired phones"];
const AA_CARPLAY: usize = 0;
const PAIR_PHONE: usize = 1;
const WIRELESS: usize = 2;
const PAIRED_PHONES: usize = 3;
/// The tiles in the order that the knob goes through them, turned right:
/// clockwise, as in the car's own menus.
const CLOCKWISE: [usize; 4] = [AA_CARPLAY, PAIR_PHONE, PAIRED_PHONES, WIRELESS];
/// The phones the list has room for, as on the CD changer menu.
const PHONE_ROWS: usize = 4;

#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub(crate) enum Page {
    #[default]
    Home,
    /// Enable, Password, Back.
    Wireless,
    /// The paired phones, then Back.
    Phones,
    /// Keep the phone selected when the page opened, across list updates.
    Phone(PhoneId),
}

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub(crate) struct Menu {
    /// Open, in place of the splash and its Connections button.
    pub(crate) shown: bool,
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
    /// Open at its home page.
    pub(crate) fn opened() -> Self {
        Self {
            shown: true,
            ..Self::default()
        }
    }

    /// Keep the highlight on the same device as names and sort order change.
    /// If it leaves the list, move to Back so the next press is harmless.
    pub(crate) fn refresh_phones(&mut self, old: &PhonesSnapshot, new: &PhonesSnapshot) {
        if self.page == Page::Phones {
            if let Some(selected) = old.paired.get(self.selected) {
                self.selected = phone_row(new, &selected.id);
            }
        }
    }

    fn rows(&self) -> usize {
        match self.page {
            Page::Home => TILES.len(),
            Page::Wireless | Page::Phone(_) => 3,
            Page::Phones => PHONE_ROWS + 1,
        }
    }

    /// The tile after the selected one as the knob turns, right or left.
    fn next_tile(&self, right: bool) -> usize {
        let tiles = CLOCKWISE.len();
        let at = CLOCKWISE
            .iter()
            .position(|tile| *tile == self.selected)
            .unwrap_or(0);
        CLOCKWISE[(at + if right { 1 } else { tiles - 1 }) % tiles]
    }

    fn open(&mut self, page: Page, selected: usize) {
        self.page = page;
        self.selected = selected;
        self.password_shown = false;
    }

    /// A key's press on the menu, and what it asks for.
    pub(crate) fn press(&mut self, key: KeyAction, phones: &PhonesSnapshot) -> Option<Outcome> {
        if !self.shown {
            // The splash has one button, Connections.
            if key == KeyAction::Select {
                *self = Self::opened();
            }
            return None;
        }
        let rows = self.rows();
        match key {
            // On the tiles, up and down change row, and the knob, left and
            // right, goes round all four.
            KeyAction::Up | KeyAction::Down if self.page == Page::Home => self.selected ^= 2,
            KeyAction::Left | KeyAction::Right if self.page == Page::Home => {
                self.selected = self.next_tile(key == KeyAction::Right)
            }
            KeyAction::Up | KeyAction::Left => self.selected = (self.selected + rows - 1) % rows,
            KeyAction::Down | KeyAction::Right => self.selected = (self.selected + 1) % rows,
            KeyAction::Back => self.back(phones),
            KeyAction::Select => return self.select(phones),
            _ => {}
        }
        None
    }

    fn back(&mut self, phones: &PhonesSnapshot) {
        match &self.page {
            Page::Home => *self = Self::default(),
            Page::Wireless => self.open(Page::Home, WIRELESS),
            Page::Phones => self.open(Page::Home, PAIRED_PHONES),
            Page::Phone(id) => self.open(Page::Phones, phone_row(phones, id)),
        }
    }

    fn select(&mut self, phones: &PhonesSnapshot) -> Option<Outcome> {
        let choose = |choice| Some(Outcome::Command(ClientCommand::Choose { choice }));
        match (&self.page, self.selected) {
            // The splash tells of the phone until its picture shows.
            (Page::Home, AA_CARPLAY) => {
                *self = Self::default();
                Some(Outcome::Projection)
            }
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
                self.open(Page::Phone(phones.paired[index].id.clone()), 0);
                None
            }
            // Either, then back to the list.
            (Page::Phone(id), row @ (0 | 1)) => {
                let index = phone_row(phones, id);
                let id = id.clone();
                self.open(Page::Phones, index);
                if index == PHONE_ROWS {
                    return None;
                }
                choose(if row == 0 {
                    MenuChoice::Disconnect(id)
                } else {
                    MenuChoice::Forget(id)
                })
            }
            // Back, or a place in the list with no phone.
            (_, row) => {
                if row == self.rows() - 1 {
                    self.back(phones);
                }
                None
            }
        }
    }

    /// The page as it shows now, with the core's latest values.
    pub(crate) fn view(&self, phones: &PhonesSnapshot) -> View {
        let item = |label: &str, value: &str| (label.to_string(), value.to_string());
        let back = item("Back", "");
        let (title, items) = match &self.page {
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
                    .map(|index| {
                        item(
                            phones.paired.get(index).map_or("--", |phone| &phone.name),
                            "",
                        )
                    })
                    .chain([back])
                    .collect(),
            ),
            Page::Phone(id) => match phones.paired.iter().find(|phone| phone.id == *id) {
                Some(phone) => (
                    phone.name.clone(),
                    vec![item("Disconnect", ""), item("Forget", ""), back],
                ),
                None => {
                    return View {
                        grid: false,
                        title: "Phone unavailable".into(),
                        items: vec![back],
                        selected: 0,
                    }
                }
            },
        };
        View {
            grid: self.page == Page::Home,
            title,
            items,
            selected: self.selected,
        }
    }
}

/// The final row is Back.
fn phone_row(phones: &PhonesSnapshot, id: &PhoneId) -> usize {
    phones
        .paired
        .iter()
        .take(PHONE_ROWS)
        .position(|phone| phone.id == *id)
        .unwrap_or(PHONE_ROWS)
}
