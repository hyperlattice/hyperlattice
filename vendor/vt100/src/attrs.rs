use crate::term::BufWrite as _;

/// Represents a foreground or background color for cells.
#[derive(Eq, PartialEq, Hash, Debug, Copy, Clone, Default)]
pub enum Color {
    /// The default terminal color.
    #[default]
    Default,

    /// An indexed terminal color.
    Idx(u8),

    /// An RGB terminal color. The parameters are (red, green, blue).
    Rgb(u8, u8, u8),
}

const TEXT_MODE_INTENSITY: u8 = 0b0000_0011;
const TEXT_MODE_BOLD: u8 = 0b0000_0001;
const TEXT_MODE_DIM: u8 = 0b0000_0010;
const TEXT_MODE_ITALIC: u8 = 0b0000_0100;
const TEXT_MODE_UNDERLINE: u8 = 0b0000_1000;
const TEXT_MODE_INVERSE: u8 = 0b0001_0000;
const TEXT_MODE_BLINK: u8 = 0b0010_0000;
const TEXT_MODE_CONCEAL: u8 = 0b0100_0000;
const TEXT_MODE_STRIKETHROUGH: u8 = 0b1000_0000;

const HYPERLINK_LIMIT: usize = u16::MAX as usize;
const HYPERLINK_URI_LEN: usize = 512;

struct HyperlinkInterner {
    ids: std::collections::HashMap<&'static str, u16>,
    uris: Vec<&'static str>,
}

fn hyperlink_interner() -> &'static std::sync::Mutex<HyperlinkInterner> {
    static INTERNER: std::sync::OnceLock<std::sync::Mutex<HyperlinkInterner>> =
        std::sync::OnceLock::new();
    INTERNER.get_or_init(|| {
        std::sync::Mutex::new(HyperlinkInterner {
            ids: std::collections::HashMap::new(),
            uris: Vec::new(),
        })
    })
}

fn intern_hyperlink(uri: &str) -> u16 {
    let mut interner = hyperlink_interner().lock().unwrap();
    if let Some(id) = interner.ids.get(uri) {
        return *id;
    }
    if uri.len() > HYPERLINK_URI_LEN || interner.uris.len() >= HYPERLINK_LIMIT {
        return 0;
    }
    let uri: &'static str = Box::leak(uri.to_owned().into_boxed_str());
    let id = u16::try_from(interner.uris.len() + 1).unwrap();
    interner.uris.push(uri);
    interner.ids.insert(uri, id);
    id
}

fn hyperlink_uri(id: u16) -> Option<&'static str> {
    if id == 0 {
        return None;
    }
    hyperlink_interner()
        .lock()
        .unwrap()
        .uris
        .get(usize::from(id) - 1)
        .copied()
}

#[derive(Default, Clone, Copy, PartialEq, Eq, Hash, Debug)]
pub struct Attrs {
    pub fgcolor: Color,
    pub bgcolor: Color,
    pub mode: u8,
    hyperlink: [u8; 2],
}

impl Attrs {
    pub(crate) const fn empty() -> Self {
        Self {
            fgcolor: Color::Default,
            bgcolor: Color::Default,
            mode: 0,
            hyperlink: [0, 0],
        }
    }

    pub fn bold(&self) -> bool {
        self.mode & TEXT_MODE_BOLD != 0
    }

    pub fn dim(&self) -> bool {
        self.mode & TEXT_MODE_DIM != 0
    }

    fn intensity(&self) -> u8 {
        self.mode & TEXT_MODE_INTENSITY
    }

    pub fn set_bold(&mut self) {
        self.mode &= !TEXT_MODE_INTENSITY;
        self.mode |= TEXT_MODE_BOLD;
    }

    pub fn set_dim(&mut self) {
        self.mode &= !TEXT_MODE_INTENSITY;
        self.mode |= TEXT_MODE_DIM;
    }

    pub fn set_normal_intensity(&mut self) {
        self.mode &= !TEXT_MODE_INTENSITY;
    }

    pub fn italic(&self) -> bool {
        self.mode & TEXT_MODE_ITALIC != 0
    }

    pub fn set_italic(&mut self, italic: bool) {
        if italic {
            self.mode |= TEXT_MODE_ITALIC;
        } else {
            self.mode &= !TEXT_MODE_ITALIC;
        }
    }

    pub fn underline(&self) -> bool {
        self.mode & TEXT_MODE_UNDERLINE != 0
    }

    pub fn set_underline(&mut self, underline: bool) {
        if underline {
            self.mode |= TEXT_MODE_UNDERLINE;
        } else {
            self.mode &= !TEXT_MODE_UNDERLINE;
        }
    }

    pub fn inverse(&self) -> bool {
        self.mode & TEXT_MODE_INVERSE != 0
    }

    pub fn set_inverse(&mut self, inverse: bool) {
        if inverse {
            self.mode |= TEXT_MODE_INVERSE;
        } else {
            self.mode &= !TEXT_MODE_INVERSE;
        }
    }

    pub fn blink(&self) -> bool {
        self.mode & TEXT_MODE_BLINK != 0
    }

    pub fn set_blink(&mut self, blink: bool) {
        if blink {
            self.mode |= TEXT_MODE_BLINK;
        } else {
            self.mode &= !TEXT_MODE_BLINK;
        }
    }

    pub fn conceal(&self) -> bool {
        self.mode & TEXT_MODE_CONCEAL != 0
    }

    pub fn set_conceal(&mut self, conceal: bool) {
        if conceal {
            self.mode |= TEXT_MODE_CONCEAL;
        } else {
            self.mode &= !TEXT_MODE_CONCEAL;
        }
    }

    pub fn strikethrough(&self) -> bool {
        self.mode & TEXT_MODE_STRIKETHROUGH != 0
    }

    pub fn set_strikethrough(&mut self, strikethrough: bool) {
        if strikethrough {
            self.mode |= TEXT_MODE_STRIKETHROUGH;
        } else {
            self.mode &= !TEXT_MODE_STRIKETHROUGH;
        }
    }

    /// Returns the hyperlink target attached to these attributes.
    #[must_use]
    pub fn hyperlink(&self) -> Option<&'static str> {
        hyperlink_uri(u16::from_le_bytes(self.hyperlink))
    }

    pub(crate) fn hyperlink_id(&self) -> [u8; 2] {
        self.hyperlink
    }

    pub(crate) fn set_hyperlink_id(&mut self, id: [u8; 2]) {
        self.hyperlink = id;
    }

    pub(crate) fn reset_preserve_hyperlink(&mut self) {
        let hyperlink = self.hyperlink;
        *self = Self::default();
        self.hyperlink = hyperlink;
    }

    pub(crate) fn set_hyperlink_uri(&mut self, uri: &[u8]) {
        if uri.is_empty() {
            self.hyperlink = [0, 0];
        } else if uri.len() <= HYPERLINK_URI_LEN
            && uri.iter().all(|byte| (0x20..0x7f).contains(byte))
            && std::str::from_utf8(uri).is_ok()
        {
            let uri = std::str::from_utf8(uri).unwrap();
            self.hyperlink = intern_hyperlink(uri).to_le_bytes();
        } else {
            self.hyperlink = [0, 0];
        }
    }

    pub fn write_escape_code_diff(&self, contents: &mut Vec<u8>, other: &Self) {
        if self.hyperlink != other.hyperlink {
            contents.extend_from_slice(b"\x1b]8;;");
            if let Some(uri) = self.hyperlink() {
                contents.extend_from_slice(uri.as_bytes());
            }
            contents.extend_from_slice(b"\x1b\\");
        }
        if self != other && self == &Self::default() {
            crate::term::ClearAttrs.write_buf(contents);
            return;
        }

        let attrs = crate::term::Attrs::default();

        let attrs = if self.fgcolor == other.fgcolor {
            attrs
        } else {
            attrs.fgcolor(self.fgcolor)
        };
        let attrs = if self.bgcolor == other.bgcolor {
            attrs
        } else {
            attrs.bgcolor(self.bgcolor)
        };
        let attrs = if self.intensity() == other.intensity() {
            attrs
        } else {
            attrs.intensity(match self.intensity() {
                0 => crate::term::Intensity::Normal,
                TEXT_MODE_BOLD => crate::term::Intensity::Bold,
                TEXT_MODE_DIM => crate::term::Intensity::Dim,
                _ => unreachable!(),
            })
        };
        let attrs = if self.italic() == other.italic() {
            attrs
        } else {
            attrs.italic(self.italic())
        };
        let attrs = if self.underline() == other.underline() {
            attrs
        } else {
            attrs.underline(self.underline())
        };
        let attrs = if self.inverse() == other.inverse() {
            attrs
        } else {
            attrs.inverse(self.inverse())
        };
        let attrs = if self.blink() == other.blink() {
            attrs
        } else {
            attrs.blink(self.blink())
        };
        let attrs = if self.conceal() == other.conceal() {
            attrs
        } else {
            attrs.conceal(self.conceal())
        };
        let attrs = if self.strikethrough() == other.strikethrough() {
            attrs
        } else {
            attrs.strikethrough(self.strikethrough())
        };

        attrs.write_buf(contents);
    }
}
