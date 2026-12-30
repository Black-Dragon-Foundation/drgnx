//! The fonts as a plain value: a font for each role of the look. The editor maps its settings (`font.<role>.*`) into a
//! [`FontSettings`] (`app/src/fonts.rs`); this crate knows no settings store.

use crate::lcd::TextQuality;
use kvardi::Lp;

/// The look's text roles that are in scope.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub enum Role {
    Ui,
    UiStrong,
    UiItalic,
    Code,
    /// The code font in italic (a comment). It is made from [`Role::Code`] and has no settings of its own.
    CodeItalic,
    /// The code font with weight 600 (a text as the title of a page). It is made from [`Role::Code`] too.
    CodeStrong,
    SmallCode,
    /// Code in a list's row (12.5 px, as the row's other text).
    ListCode,
    /// [`Role::ListCode`] in italic, with no settings of its own.
    ListCodeItalic,
    Heading,
    Caption,
    Title,
    /// A page's title (the look's page `h1`: 20 px, weight 650): the start page's name.
    Display,
    /// A list's row, a notice and a sentence (12.5 px).
    Label,
    /// The name of a list's row (12.5 px, weight 600).
    LabelStrong,
    /// A button's text (12.5 px, weight 500).
    Button,
    /// The text of a small button, in a notice or a strip (12 px, weight 500).
    ButtonSmall,
    /// A path, a detail and the status bar (12 px).
    Small,
    /// [`Role::Small`] with digits that all have one width (a time in a column). It has no settings of its own.
    Digits,
    /// A section's title (11.5 px, weight 600).
    Section,
    /// A git letter (the code font, 11 px, weight 600).
    Mark,
    /// The heading of a group of rows in a list (12 px, weight 600).
    Group,
    /// A small word on a tag in a text (10.5 px, weight 600).
    Tag,
    /// The title of a page that has nothing to show (14 px, weight 600).
    State,
    /// The words of a setting in a page (13 px, weight 500).
    UiMedium,
    /// A line of a compare view (the code font, 12.5 px on 21 px lines).
    Compare,
    /// How long ago something was, in a narrow row (11.5 px), with digits that all have one width.
    Time,
    /// The letters in the disc of an agent or a person (9 px, weight 700).
    Sign,
    /// What is typed in the field that a card is for (15 px): the palette's.
    Field,
}

impl Role {
    pub const ALL: [Role; 25] = [
        Role::Ui,
        Role::UiStrong,
        Role::UiItalic,
        Role::Code,
        Role::SmallCode,
        Role::ListCode,
        Role::Heading,
        Role::Caption,
        Role::Title,
        Role::Display,
        Role::Label,
        Role::LabelStrong,
        Role::Button,
        Role::ButtonSmall,
        Role::Small,
        Role::Section,
        Role::Mark,
        Role::Group,
        Role::Tag,
        Role::State,
        Role::UiMedium,
        Role::Compare,
        Role::Time,
        Role::Sign,
        Role::Field,
    ];

    /// The role's name in a setting key (`font.<name>.family`).
    pub fn name(self) -> &'static str {
        match self {
            Role::Ui => "ui",
            Role::UiStrong => "ui-strong",
            Role::UiItalic => "ui-italic",
            Role::Code => "code",
            Role::CodeItalic => "code-italic",
            Role::CodeStrong => "code-strong",
            Role::SmallCode => "small-code",
            Role::ListCode => "list-code",
            Role::ListCodeItalic => "list-code-italic",
            Role::Heading => "heading",
            Role::Caption => "caption",
            Role::Title => "title",
            Role::Display => "display",
            Role::Label => "label",
            Role::LabelStrong => "label-strong",
            Role::Button => "button",
            Role::ButtonSmall => "button-small",
            Role::Small => "small",
            Role::Digits => "digits",
            Role::Section => "section",
            Role::Mark => "mark",
            Role::Group => "group",
            Role::Tag => "tag",
            Role::State => "state",
            Role::UiMedium => "ui-medium",
            Role::Compare => "compare",
            Role::Time => "time",
            Role::Sign => "sign",
            Role::Field => "field",
        }
    }

    fn index(self) -> usize {
        Role::ALL.iter().position(|r| *r == self).unwrap_or(0)
    }
}

/// One role's font.
#[derive(Clone, Debug, PartialEq)]
pub struct RoleFont {
    /// A family name, or a generic one (`sans`, `monospace`): fontconfig picks what is installed.
    pub family: String,
    /// The size in logical px.
    pub size: Lp,
    /// CSS weight, 100 to 900.
    pub weight: u16,
    pub italic: bool,
    /// The height of a line in logical px.
    pub line_height: Lp,
}

impl RoleFont {
    pub fn new(family: &str, size: f32, weight: u16, line_height: f32) -> RoleFont {
        RoleFont {
            family: family.to_string(),
            size: Lp(size),
            weight,
            italic: false,
            line_height: Lp(line_height),
        }
    }
}

/// A font for every role.
#[derive(Clone, Debug, PartialEq)]
pub struct FontSettings {
    roles: [RoleFont; Role::ALL.len()],
    /// [`Role::Code`] and [`Role::ListCode`] in italic, kept by [`FontSettings::set`].
    italics: [RoleFont; 2],
    /// [`Role::CodeStrong`], kept by [`FontSettings::set`].
    strong: RoleFont,
    quality: TextQuality,
}

/// The code font FONT with the weight of a title.
fn strong(font: RoleFont) -> RoleFont {
    RoleFont {
        weight: 600,
        ..font
    }
}

impl Default for FontSettings {
    /// The approved look's fonts: Adwaita Sans for the interface at 13 px, JetBrains Mono for code at 13.5 px on 21 px
    /// lines.
    fn default() -> FontSettings {
        let ui = |size: f32, weight: u16, lh: f32| RoleFont::new("Adwaita Sans", size, weight, lh);
        let code = |size: f32, lh: f32| RoleFont::new("JetBrains Mono", size, 400, lh);
        let italic = |font: RoleFont| RoleFont {
            italic: true,
            ..font
        };
        FontSettings {
            italics: [italic(code(13.5, 21.0)), italic(code(12.5, 18.0))],
            strong: strong(code(13.5, 21.0)),
            roles: [
                ui(13.0, 400, 18.0),
                ui(13.0, 600, 18.0),
                RoleFont {
                    italic: true,
                    ..ui(13.0, 400, 18.0)
                },
                code(13.5, 21.0),
                code(12.0, 18.0),
                code(12.5, 18.0),
                ui(15.0, 600, 22.0),
                ui(11.0, 400, 15.0),
                ui(13.0, 600, 18.0),
                ui(20.0, 650, 28.0),
                ui(12.5, 400, 18.0),
                ui(12.5, 600, 18.0),
                ui(12.5, 500, 18.0),
                ui(12.0, 500, 16.0),
                ui(12.0, 400, 16.0),
                ui(11.5, 600, 16.0),
                RoleFont::new("JetBrains Mono", 11.0, 600, 15.0),
                ui(12.0, 600, 16.0),
                ui(10.5, 600, 16.0),
                ui(14.0, 600, 20.0),
                ui(13.0, 500, 18.0),
                code(12.5, 21.0),
                ui(11.5, 400, 16.0),
                ui(9.0, 700, 12.0),
                ui(15.0, 400, 22.0),
            ],
            quality: TextQuality::default(),
        }
    }
}

impl FontSettings {
    pub fn get(&self, role: Role) -> &RoleFont {
        match role {
            Role::CodeItalic => &self.italics[0],
            Role::ListCodeItalic => &self.italics[1],
            Role::CodeStrong => &self.strong,
            Role::Digits => self.get(Role::Small),
            _ => &self.roles[role.index()],
        }
    }

    pub fn set(&mut self, role: Role, font: RoleFont) {
        let of = match role {
            Role::Code => Some(0),
            Role::ListCode => Some(1),
            Role::CodeItalic | Role::ListCodeItalic | Role::CodeStrong | Role::Digits => return,
            _ => None,
        };
        if let Some(i) = of {
            self.italics[i] = RoleFont {
                italic: true,
                ..font.clone()
            };
        }
        if role == Role::Code {
            self.strong = strong(font.clone());
        }
        self.roles[role.index()] = font;
    }

    /// The text quality (`text.*`): part of the fonts, so a change is a new generation and no old mask is found again.
    pub fn quality(&self) -> TextQuality {
        self.quality
    }

    pub fn set_quality(&mut self, q: TextQuality) {
        self.quality = q;
    }
}
