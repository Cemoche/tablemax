//! Diagram images saved to a file (`diagram_export_save`): the webview renders a PNG or an
//! SVG and sends its bytes as the raw body of the command, with two headers; Rust checks
//! the bytes, opens the native save dialog over the calling window and writes the file
//! through a part file ([`file::write_whole`]).
//!
//! The webview chooses the bytes, the user chooses the place. The webview sends no path:
//! only a suggested name ([`NAME_HEADER`], percent-encoded), which
//! [`dialog::suggested_name`](super::dialog::suggested_name) turns into one plain file name
//! with the extension of the format. Everything is checked before the dialog opens
//! ([`check_image`]): a refused image never shows a dialog.
//!
//! Memory: Tauri hands the command the whole body, already read into memory (no
//! streaming, no limit of its own), so [`MAX_IMAGE_BYTES`] bounds what this module copies
//! and writes, not what the webview can send.

use std::ffi::OsString;
use std::future::Future;
use std::path::PathBuf;
use std::sync::Mutex;

use serde::{Deserialize, Serialize};
use tauri::http::HeaderMap;
use tauri::ipc::InvokeBody;

use super::dialog::SaveKind;
use super::file;
use crate::error::{AppError, AppResult, ErrorKind};

/// Largest image accepted, in bytes.
pub const MAX_IMAGE_BYTES: usize = 256 * 1024 * 1024;
/// `png` or `svg`.
pub const FORMAT_HEADER: &str = "x-tablemax-format";
/// The suggested file name, percent-encoded UTF-8 (`encodeURIComponent`).
pub const NAME_HEADER: &str = "x-tablemax-name";
/// Longest [`NAME_HEADER`] value, in bytes: 120 characters of 4 UTF-8 bytes, each byte
/// written `%XX`, fit.
pub const MAX_NAME_HEADER_BYTES: usize = 2048;
/// Longest [`FORMAT_HEADER`] value read, in bytes.
const MAX_FORMAT_HEADER_BYTES: usize = 16;

/// The format of a diagram image.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum ImageFormat {
    Png,
    Svg,
}

impl ImageFormat {
    pub fn save_kind(self) -> SaveKind {
        match self {
            ImageFormat::Png => SaveKind::Png,
            ImageFormat::Svg => SaveKind::Svg,
        }
    }
}

/// The file an image was saved to, for display only: its name (not the folder) and its
/// size.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct SavedFile {
    pub file_name: String,
    pub bytes: u64,
}

fn invalid(message: impl Into<String>) -> AppError {
    AppError::new(ErrorKind::Invalid, message)
}

/// The image bytes: the command's body must be raw (`invoke(cmd, Uint8Array, …)`), not JSON.
pub fn raw_body(body: &InvokeBody) -> AppResult<&[u8]> {
    match body {
        InvokeBody::Raw(bytes) => Ok(bytes),
        InvokeBody::Json(_) => Err(invalid("the image must be sent as raw bytes, not as JSON")),
    }
}

/// The value of header `name`: present exactly once, at most `max` bytes, visible ASCII
/// only (no space, no control, nothing above `~`).
fn header<'h>(headers: &'h HeaderMap, name: &str, max: usize) -> AppResult<&'h str> {
    let mut values = headers.get_all(name).iter();
    let value = match (values.next(), values.next()) {
        (Some(value), None) => value,
        (None, _) => return Err(invalid(format!("the {name} header is missing"))),
        (Some(_), Some(_)) => return Err(invalid(format!("the {name} header is repeated"))),
    };
    let bytes = value.as_bytes();
    if bytes.len() > max {
        return Err(invalid(format!("the {name} header is longer than {max} bytes")));
    }
    if !bytes.iter().all(|b| (0x21..=0x7e).contains(b)) {
        return Err(invalid(format!(
            "the {name} header must be percent-encoded visible ASCII"
        )));
    }
    value
        .to_str()
        .map_err(|_| invalid(format!("the {name} header must be visible ASCII")))
}

/// Strict percent-decoding: `%` is always followed by two hex digits, the result is UTF-8
/// and holds no NUL. Everything else is kept as it is (`+` stays `+`).
fn percent_decode(value: &str) -> AppResult<String> {
    let bad = || invalid(format!("the {NAME_HEADER} header is not valid percent-encoding"));
    let hex = |b: Option<&u8>| b.and_then(|b| char::from(*b).to_digit(16));
    let bytes = value.as_bytes();
    let mut out = Vec::with_capacity(bytes.len());
    let mut i = 0;
    while i < bytes.len() {
        if bytes[i] == b'%' {
            let (Some(high), Some(low)) = (hex(bytes.get(i + 1)), hex(bytes.get(i + 2))) else {
                return Err(bad());
            };
            // Two hex digits: at most 0xFF.
            out.push((high * 16 + low) as u8);
            i += 3;
        } else {
            out.push(bytes[i]);
            i += 1;
        }
    }
    let name = String::from_utf8(out)
        .map_err(|_| invalid(format!("the {NAME_HEADER} header does not decode to UTF-8 text")))?;
    if name.contains('\0') {
        return Err(invalid("the image name contains a NUL character"));
    }
    Ok(name)
}

/// The image format ([`FORMAT_HEADER`]: exactly `png` or `svg`) and the suggested name
/// ([`NAME_HEADER`], percent-decoded; not yet a file name, see `dialog::suggested_name`).
/// Missing, repeated or malformed → `Invalid`.
pub fn parse_headers(headers: &HeaderMap) -> AppResult<(ImageFormat, String)> {
    let format = match header(headers, FORMAT_HEADER, MAX_FORMAT_HEADER_BYTES)? {
        "png" => ImageFormat::Png,
        "svg" => ImageFormat::Svg,
        _ => return Err(invalid("unknown image format: expected png or svg")),
    };
    let name = percent_decode(header(headers, NAME_HEADER, MAX_NAME_HEADER_BYTES)?)?;
    Ok((format, name))
}

/// Refuses (`Invalid`) an empty image, one above [`MAX_IMAGE_BYTES`], and one that is not
/// what `f` says: see [`check_png`] and [`check_svg`].
pub fn check_image(f: ImageFormat, bytes: &[u8]) -> AppResult<()> {
    check_size(bytes)?;
    match f {
        ImageFormat::Png => check_png(bytes),
        ImageFormat::Svg => check_svg(bytes),
    }
}

/// The part of [`check_image`] that does not read the bytes: empty, or above
/// [`MAX_IMAGE_BYTES`] → `Invalid`.
pub fn check_size(bytes: &[u8]) -> AppResult<()> {
    if bytes.is_empty() {
        return Err(invalid("the image is empty"));
    }
    if bytes.len() > MAX_IMAGE_BYTES {
        return Err(invalid(format!(
            "the image is larger than {} MiB",
            MAX_IMAGE_BYTES / (1024 * 1024)
        )));
    }
    Ok(())
}

const PNG_SIGNATURE: [u8; 8] = [0x89, b'P', b'N', b'G', 0x0D, 0x0A, 0x1A, 0x0A];
/// The first chunk of a PNG: its length (13) and type.
const PNG_IHDR: [u8; 8] = [0, 0, 0, 13, b'I', b'H', b'D', b'R'];
/// The last chunk of a PNG: length 0, `IEND`, and its CRC (always the same).
const PNG_IEND: [u8; 12] = [0, 0, 0, 0, b'I', b'E', b'N', b'D', 0xAE, 0x42, 0x60, 0x82];
/// Signature and IHDR chunk (length, type, 13 bytes, CRC).
const PNG_HEAD_BYTES: usize = 8 + 25;

/// A PNG as a canvas writes it, checked without decoding: the signature, then an `IHDR`
/// chunk of 13 bytes with a width and a height in 1..=2³¹−1, and `IEND` at the very end
/// (a cut file is refused).
fn check_png(bytes: &[u8]) -> AppResult<()> {
    if !bytes.starts_with(&PNG_SIGNATURE) {
        return Err(invalid("not a PNG image: the PNG signature is missing"));
    }
    if bytes.len() < PNG_HEAD_BYTES || bytes[8..16] != PNG_IHDR {
        return Err(invalid("not a PNG image: it does not start with its IHDR header"));
    }
    let side = |at: usize| u32::from_be_bytes([bytes[at], bytes[at + 1], bytes[at + 2], bytes[at + 3]]);
    let valid = |n: u32| (1..=i32::MAX as u32).contains(&n);
    if !valid(side(16)) || !valid(side(20)) {
        return Err(invalid("not a PNG image: its width or height is not valid"));
    }
    if bytes.len() < PNG_HEAD_BYTES + PNG_IEND.len() || !bytes.ends_with(&PNG_IEND) {
        return Err(invalid("the PNG image is incomplete: it does not end with IEND"));
    }
    Ok(())
}

/// The elements a diagram image may contain: what `features/diagram/svg.ts` draws. No
/// prefix (`svg:script`), no other element (`script`, `foreignObject`, `style`, `a`,
/// `use`, `image`, `animate`, `set`, …).
pub const SVG_ELEMENTS: &[&str] = &[
    "svg", "g", "title", "desc", "rect", "path", "line", "polyline", "polygon", "circle",
    "ellipse", "text", "tspan",
];
/// The only namespace an `xmlns` attribute may declare.
pub const SVG_NAMESPACE: &str = "http://www.w3.org/2000/svg";
/// The only attributes with a prefix.
const PREFIXED_ATTRIBUTES: &[&str] = &["xml:space", "xml:lang"];
/// XML's predefined entities, the only references allowed (a character reference such as
/// `&#x3c;` could spell anything).
const ENTITIES: &[&str] = &["amp;", "lt;", "gt;", "quot;", "apos;"];
/// What an attribute value must not contain, compared without ASCII whitespace and
/// ignoring case: a way to fetch or run something (a CSS escape `\` included), and the CSS
/// functions that take a URL as a string (also refused through their quotes, see
/// [`SvgScan::attribute`]).
const ACTIVE_VALUE_PARTS: &[&str] = &[
    "url(",
    "image-set(",
    "image(",
    "cross-fade(",
    "src(",
    "element(",
    "paint(",
    "javascript:",
    "vbscript:",
    "data:",
    "http:",
    "https:",
    "file:",
    "//",
    "@import",
    "expression(",
    "\\",
];
/// Deepest element nesting.
pub const MAX_SVG_DEPTH: usize = 64;
/// Longest XML declaration (`<?xml … ?>`), in bytes.
const MAX_XML_DECLARATION: usize = 256;

fn svg_refused(why: impl std::fmt::Display) -> AppError {
    invalid(format!("the SVG image was refused: {why}"))
}

/// An SVG that can only be drawn: valid UTF-8 without a byte order mark or control
/// characters (tab and line breaks aside); an optional `<?xml …?>` declaration (UTF-8 if
/// it names an encoding), comments and white space, then one `<svg>` root element and
/// nothing after it but comments and white space. Inside: only [`SVG_ELEMENTS`], properly
/// nested, at most [`MAX_SVG_DEPTH`] deep; no DOCTYPE, CDATA, entity declaration or
/// processing instruction; no `on…` event handler, `href` (any prefix) or `style`
/// attribute; `xmlns` only for [`SVG_NAMESPACE`]; no attribute value holding a URL, a
/// script or a CSS function that takes one ([`ACTIVE_VALUE_PARTS`]), nor a quote (a CSS
/// string); only the five predefined entities. Text content is free (a table named
/// `javascript:` is text that does nothing).
///
/// A conservative scan in one pass, not an XML parser: it refuses more than XML does
/// (comments holding `<`, `>` or `--`, character references), never less of what matters
/// here.
fn check_svg(bytes: &[u8]) -> AppResult<()> {
    let text = std::str::from_utf8(bytes).map_err(|_| svg_refused("it is not valid UTF-8"))?;
    if text.starts_with('\u{FEFF}') {
        return Err(svg_refused("it starts with a byte order mark"));
    }
    if let Some(at) = bytes
        .iter()
        .position(|&b| b < 0x20 && !matches!(b, b'\t' | b'\n' | b'\r'))
    {
        return Err(svg_refused(format!("control character at byte {at}")));
    }
    // XML forbids these two code points everywhere: the written file would not parse.
    if let Some((at, _)) = text.char_indices().find(|&(_, c)| c == '\u{FFFE}' || c == '\u{FFFF}') {
        return Err(svg_refused(format!("a character not allowed in XML at byte {at}")));
    }
    SvgScan {
        s: bytes,
        at: 0,
        open: Vec::new(),
        root: Root::Before,
    }
    .run()
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Root {
    Before,
    Inside,
    After,
}

struct SvgScan<'a> {
    s: &'a [u8],
    at: usize,
    /// The open elements, the innermost last.
    open: Vec<&'a str>,
    root: Root,
}

fn is_space(b: u8) -> bool {
    matches!(b, b' ' | b'\t' | b'\n' | b'\r')
}

/// Shown in a message: a name of ASCII name characters, cut.
fn shown(name: &str) -> &str {
    &name[..name.len().min(40)]
}

impl<'a> SvgScan<'a> {
    fn rest(&self) -> &'a [u8] {
        &self.s[self.at..]
    }

    fn malformed(&self) -> AppError {
        svg_refused(format!("malformed markup at byte {}", self.at))
    }

    fn run(mut self) -> AppResult<()> {
        if self.rest().starts_with(b"<?xml") && self.s.get(5).is_some_and(|&b| is_space(b)) {
            self.declaration()?;
        }
        while self.at < self.s.len() {
            let next = memchr::memchr(b'<', self.rest()).map_or(self.s.len(), |i| self.at + i);
            self.text(self.at, next)?;
            self.at = next;
            let rest = self.rest();
            if rest.is_empty() {
                break;
            } else if rest.starts_with(b"<!--") {
                self.comment()?;
            } else if rest.starts_with(b"<!") {
                return Err(svg_refused(format!(
                    "a DOCTYPE, CDATA section or other declaration at byte {}",
                    self.at
                )));
            } else if rest.starts_with(b"<?") {
                return Err(svg_refused(format!(
                    "a processing instruction at byte {}",
                    self.at
                )));
            } else if rest.starts_with(b"</") {
                self.end_tag()?;
            } else {
                self.start_tag()?;
            }
        }
        match self.root {
            Root::After => Ok(()),
            Root::Before => Err(svg_refused("there is no <svg> element")),
            Root::Inside => Err(svg_refused("it is incomplete: an element is not closed")),
        }
    }

    /// `<?xml …?>` at byte 0: `version`, `encoding` (UTF-8 only) and `standalone`, each at
    /// most once, nothing else.
    fn declaration(&mut self) -> AppResult<()> {
        let head = &self.s[..self.s.len().min(MAX_XML_DECLARATION)];
        let end = memchr::memmem::find(head, b"?>")
            .ok_or_else(|| svg_refused("the XML declaration is not closed"))?;
        let inner = &head[5..end];
        let allowed = |b: &u8| b.is_ascii_alphanumeric() || is_space(*b) || b"=\"'.-_".contains(b);
        if !inner.iter().all(allowed) {
            return Err(svg_refused("unexpected characters in the XML declaration"));
        }
        let bad = || svg_refused("the XML declaration is malformed");
        let mut seen: Vec<&[u8]> = Vec::new();
        let mut i = 0;
        loop {
            while inner.get(i).is_some_and(|b| is_space(*b)) {
                i += 1;
            }
            if i == inner.len() {
                break;
            }
            let name_len = inner[i..].iter().take_while(|b| b.is_ascii_alphabetic()).count();
            let name = &inner[i..i + name_len];
            i += name_len;
            while inner.get(i).is_some_and(|b| is_space(*b)) {
                i += 1;
            }
            if inner.get(i) != Some(&b'=') {
                return Err(bad());
            }
            i += 1;
            while inner.get(i).is_some_and(|b| is_space(*b)) {
                i += 1;
            }
            let quote = *inner.get(i).filter(|q| **q == b'"' || **q == b'\'').ok_or_else(bad)?;
            let len = memchr::memchr(quote, &inner[i + 1..]).ok_or_else(bad)?;
            let value = &inner[i + 1..i + 1 + len];
            i += len + 2;
            if !matches!(name, b"version" | b"encoding" | b"standalone") {
                return Err(bad());
            }
            if seen.contains(&name) {
                return Err(svg_refused("the XML declaration repeats an attribute"));
            }
            seen.push(name);
            if name == b"encoding" && !value.eq_ignore_ascii_case(b"utf-8") {
                return Err(svg_refused("the XML declaration names an encoding other than UTF-8"));
            }
        }
        self.at = end + 2;
        Ok(())
    }

    /// Text between markup, `s[from..to]`: only white space outside the root element;
    /// inside, any text whose references are predefined entities.
    fn text(&self, from: usize, to: usize) -> AppResult<()> {
        let text = &self.s[from..to];
        if self.root != Root::Inside {
            if let Some(i) = text.iter().position(|b| !is_space(*b)) {
                return Err(svg_refused(format!(
                    "text outside the <svg> element at byte {}",
                    from + i
                )));
            }
            return Ok(());
        }
        // `]]>` is not allowed in XML text, though no CDATA section is open.
        if let Some(i) = memchr::memmem::find(text, b"]]>") {
            return Err(svg_refused(format!("]]> in the text at byte {}", from + i)));
        }
        check_entities(text, from)
    }

    /// `<!-- … -->`, its text without `<`, `>` or `--` and not ending in `-` (no comment
    /// that another parser could end early, such as `<!-->`).
    fn comment(&mut self) -> AppResult<()> {
        let body_at = self.at + 4;
        let len = memchr::memmem::find(&self.s[body_at..], b"-->")
            .ok_or_else(|| svg_refused(format!("a comment is not closed at byte {}", self.at)))?;
        let body = &self.s[body_at..body_at + len];
        if body.contains(&b'<')
            || body.contains(&b'>')
            || memchr::memmem::find(body, b"--").is_some()
            || body.ends_with(b"-")
        {
            return Err(svg_refused(format!(
                "a comment holding <, > or -- at byte {}",
                self.at
            )));
        }
        self.at = body_at + len + 3;
        Ok(())
    }

    /// An element or attribute name at `self.at`: an ASCII letter or `_`, then ASCII
    /// letters, digits, `-`, `_`, `.` or `:`. Empty when none starts there.
    fn name(&mut self) -> &'a str {
        let rest = self.rest();
        let len = match rest.first() {
            Some(b) if b.is_ascii_alphabetic() || *b == b'_' => rest
                .iter()
                .position(|b| !(b.is_ascii_alphanumeric() || b"-_.:".contains(b)))
                .unwrap_or(rest.len()),
            _ => 0,
        };
        self.at += len;
        // ASCII only, so UTF-8.
        std::str::from_utf8(&rest[..len]).unwrap_or_default()
    }

    fn skip_space(&mut self) -> usize {
        let n = self.rest().iter().take_while(|b| is_space(**b)).count();
        self.at += n;
        n
    }

    fn start_tag(&mut self) -> AppResult<()> {
        self.at += 1;
        let name = self.name();
        if name.is_empty() {
            return Err(self.malformed());
        }
        if !SVG_ELEMENTS.contains(&name) {
            return Err(svg_refused(format!("<{}> is not an allowed element", shown(name))));
        }
        match self.root {
            Root::Before if name != "svg" => {
                return Err(svg_refused("the root element is not <svg>"));
            }
            Root::Before => self.root = Root::Inside,
            Root::Inside => {}
            Root::After => return Err(svg_refused("there is markup after the <svg> element")),
        }
        let mut seen: Vec<&str> = Vec::new();
        loop {
            let spaced = self.skip_space() > 0;
            match self.rest().first() {
                Some(b'>') => {
                    self.at += 1;
                    self.open.push(name);
                    if self.open.len() > MAX_SVG_DEPTH {
                        return Err(svg_refused(format!(
                            "elements are nested deeper than {MAX_SVG_DEPTH}"
                        )));
                    }
                    return Ok(());
                }
                Some(b'/') if self.rest().starts_with(b"/>") => {
                    self.at += 2;
                    if self.open.is_empty() {
                        self.root = Root::After;
                    }
                    return Ok(());
                }
                Some(_) if spaced => self.attribute(&mut seen)?,
                _ => return Err(self.malformed()),
            }
        }
    }

    fn attribute(&mut self, seen: &mut Vec<&'a str>) -> AppResult<()> {
        let name = self.name();
        if name.is_empty() {
            return Err(self.malformed());
        }
        if seen.contains(&name) {
            return Err(svg_refused(format!(
                "an element repeats the attribute {}",
                shown(name)
            )));
        }
        seen.push(name);
        let lower = name.to_ascii_lowercase();
        if lower.starts_with("on") {
            return Err(svg_refused(format!(
                "the event handler attribute {} is not allowed",
                shown(name)
            )));
        }
        if (name.contains(':') && !PREFIXED_ATTRIBUTES.contains(&name))
            || lower == "href"
            || lower == "style"
        {
            return Err(svg_refused(format!(
                "the attribute {} is not allowed",
                shown(name)
            )));
        }
        self.skip_space();
        if self.rest().first() != Some(&b'=') {
            return Err(self.malformed());
        }
        self.at += 1;
        self.skip_space();
        let quote = match self.rest().first() {
            Some(&q) if q == b'"' || q == b'\'' => q,
            _ => return Err(self.malformed()),
        };
        let from = self.at + 1;
        let len = memchr::memchr(quote, &self.s[from..]).ok_or_else(|| self.malformed())?;
        let value = &self.s[from..from + len];
        self.at = from + len + 1;
        if value.contains(&b'<') {
            return Err(svg_refused(format!("a < in an attribute value at byte {from}")));
        }
        check_entities(value, from)?;
        if name == "xmlns" {
            if value != SVG_NAMESPACE.as_bytes() {
                return Err(svg_refused("xmlns declares a namespace other than SVG's"));
            }
            return Ok(());
        }
        let compact: Vec<u8> = value
            .iter()
            .filter(|b| !is_space(**b))
            .map(u8::to_ascii_lowercase)
            .collect();
        if let Some(part) = ACTIVE_VALUE_PARTS
            .iter()
            .find(|p| memchr::memmem::find(&compact, p.as_bytes()).is_some())
        {
            return Err(svg_refused(format!(
                "the value of {} holds {part}, which can fetch or run something",
                shown(name)
            )));
        }
        // A quote: a CSS string can name a URL without `url(` (`image-set('m.png' 1x)`).
        if value.contains(&b'"')
            || value.contains(&b'\'')
            || memchr::memmem::find(value, b"&quot;").is_some()
            || memchr::memmem::find(value, b"&apos;").is_some()
        {
            return Err(svg_refused(format!(
                "the value of {} holds a quote (a CSS string can name a URL)",
                shown(name)
            )));
        }
        Ok(())
    }

    fn end_tag(&mut self) -> AppResult<()> {
        self.at += 2;
        let name = self.name();
        self.skip_space();
        if name.is_empty() || self.rest().first() != Some(&b'>') {
            return Err(self.malformed());
        }
        self.at += 1;
        if self.open.pop() != Some(name) {
            return Err(svg_refused(format!(
                "the end tag </{}> does not close the open element",
                shown(name)
            )));
        }
        if self.open.is_empty() {
            self.root = Root::After;
        }
        Ok(())
    }
}

/// Every `&` in `text` (at `offset` in the image) starts one of [`ENTITIES`].
fn check_entities(text: &[u8], offset: usize) -> AppResult<()> {
    for i in memchr::memchr_iter(b'&', text) {
        let after = &text[i + 1..];
        if !ENTITIES.iter().any(|e| after.starts_with(e.as_bytes())) {
            return Err(svg_refused(format!(
                "a character reference or an entity other than &amp; &lt; &gt; &quot; &apos; \
                 at byte {}",
                offset + i
            )));
        }
    }
    Ok(())
}

/// Windows with a save dialog of [`save_image`] open, by label: one at a time per window.
pub struct OpenDialogs(Mutex<Vec<String>>);

impl OpenDialogs {
    pub const fn new() -> Self {
        OpenDialogs(Mutex::new(Vec::new()))
    }

    /// Notes a dialog open in window `label` until the guard is dropped; `Invalid` when
    /// one is open there already.
    pub fn open(&self, label: &str) -> AppResult<OpenDialog<'_>> {
        let mut open = self.0.lock().unwrap_or_else(|e| e.into_inner());
        if open.iter().any(|l| l == label) {
            return Err(invalid("a save dialog is already open in this window"));
        }
        open.push(label.to_owned());
        Ok(OpenDialog {
            dialogs: self,
            label: label.to_owned(),
        })
    }
}

impl Default for OpenDialogs {
    fn default() -> Self {
        Self::new()
    }
}

/// A dialog open in a window, forgotten when dropped.
pub struct OpenDialog<'a> {
    dialogs: &'a OpenDialogs,
    label: String,
}

impl Drop for OpenDialog<'_> {
    fn drop(&mut self) {
        let mut open = self.dialogs.0.lock().unwrap_or_else(|e| e.into_inner());
        open.retain(|l| *l != self.label);
    }
}

/// The dialogs of `diagram_export_save`.
pub static SAVE_DIALOGS: OpenDialogs = OpenDialogs::new();

/// The chosen path with the extension of `kind` added when it has another one or none
/// (`foo.html` → `foo.html.png`, `foo` → `foo.png`; `foo.PNG` stays): the GTK, portal and
/// Windows dialogs write the typed name as it is, and the image must not land in a file
/// another program opens as something else (a PNG's text chunks under `.html`). `false`
/// when the name changed: the dialog did not ask about replacing that one.
fn with_extension(chosen: PathBuf, kind: SaveKind) -> (PathBuf, bool) {
    let ext = kind.extension();
    let Some(name) = chosen.file_name() else {
        return (chosen, true);
    };
    if chosen
        .extension()
        .is_some_and(|e| e.to_string_lossy().eq_ignore_ascii_case(ext))
    {
        return (chosen, true);
    }
    let mut name = OsString::from(name);
    name.push(format!(".{ext}"));
    (chosen.with_file_name(name), false)
}

/// Saves an image: [`check_image`] first (a refused image never opens the dialog), then
/// `pick` (the save dialog, given the kind and the suggested name `stem`; `None` when
/// cancelled: nothing is written), then [`file::write_whole`] off the async threads to the
/// chosen path, which may replace a file the dialog asked about; when the chosen name does
/// not end in the format's extension, it is added ([`with_extension`]) and a file under
/// that new name is never replaced ([`file::write_whole_new`]).
pub async fn save_image<P, Fut>(
    f: ImageFormat,
    stem: &str,
    bytes: Vec<u8>,
    pick: P,
) -> AppResult<Option<SavedFile>>
where
    P: FnOnce(SaveKind, String) -> Fut,
    Fut: Future<Output = AppResult<Option<PathBuf>>>,
{
    check_image(f, &bytes)?;
    let Some(chosen) = pick(f.save_kind(), stem.to_owned()).await? else {
        return Ok(None);
    };
    let (target, confirmed) = with_extension(chosen, f.save_kind());
    let file_name = target
        .file_name()
        .map(|n| n.to_string_lossy().into_owned())
        .unwrap_or_default();
    let written = tokio::task::spawn_blocking(move || {
        if confirmed {
            file::write_whole(&target, &bytes)
        } else {
            file::write_whole_new(&target, &bytes)
        }
    })
    .await
    .map_err(AppError::from)??;
    Ok(Some(SavedFile {
        file_name,
        bytes: written,
    }))
}

#[cfg(test)]
mod tests {
    use std::path::Path;
    use std::sync::Arc;
    use std::sync::atomic::{AtomicUsize, Ordering::SeqCst};

    use tauri::http::HeaderValue;

    use super::*;
    use crate::transfer::dialog::suggested_name;

    /// A complete PNG as far as [`check_png`] looks: signature, IHDR of `w` × `h`, IEND.
    fn png(w: u32, h: u32) -> Vec<u8> {
        let mut v = PNG_SIGNATURE.to_vec();
        v.extend_from_slice(&PNG_IHDR);
        v.extend_from_slice(&w.to_be_bytes());
        v.extend_from_slice(&h.to_be_bytes());
        v.extend_from_slice(&[8, 6, 0, 0, 0]);
        v.extend_from_slice(&[0x12, 0x34, 0x56, 0x78]);
        v.extend_from_slice(&PNG_IEND);
        v
    }

    fn kind_of(r: AppResult<()>) -> Option<ErrorKind> {
        r.err().map(|e| e.kind)
    }

    fn svg_ok(s: &str) {
        if let Err(e) = check_image(ImageFormat::Svg, s.as_bytes()) {
            panic!("refused {s:?}: {}", e.message);
        }
    }

    fn svg_refused_with(s: &str, part: &str) {
        match check_image(ImageFormat::Svg, s.as_bytes()) {
            Ok(()) => panic!("accepted {s:?}"),
            Err(e) => {
                assert_eq!(e.kind, ErrorKind::Invalid, "{s:?}");
                assert!(e.message.contains(part), "{s:?}: {}", e.message);
            }
        }
    }

    fn headers(pairs: &[(&str, &str)]) -> HeaderMap {
        let mut h = HeaderMap::new();
        for (k, v) in pairs {
            h.append(
                tauri::http::HeaderName::from_bytes(k.as_bytes()).unwrap(),
                HeaderValue::from_bytes(v.as_bytes()).unwrap(),
            );
        }
        h
    }

    #[test]
    fn png_requires_the_png_signature() {
        assert_eq!(kind_of(check_image(ImageFormat::Png, &png(800, 600))), None);
        assert_eq!(kind_of(check_image(ImageFormat::Png, &png(1, i32::MAX as u32))), None);
        let refused = |bytes: &[u8], part: &str| {
            let e = check_image(ImageFormat::Png, bytes).unwrap_err();
            assert_eq!(e.kind, ErrorKind::Invalid);
            assert!(e.message.contains(part), "{}", e.message);
        };
        // No signature: SVG text, a GIF, JPEG, the signature cut or altered.
        refused(b"<svg xmlns=\"http://www.w3.org/2000/svg\"/>", "signature");
        refused(b"GIF89a\x01\x00\x01\x00", "signature");
        refused(&[0xFF, 0xD8, 0xFF, 0xE0, 0, 0x10, b'J', b'F'], "signature");
        refused(&PNG_SIGNATURE[..7], "signature");
        let mut lower = png(8, 8);
        lower[1] = b'p';
        refused(&lower, "signature");
        // The signature followed by anything else than a 13-byte IHDR.
        let mut prefixed = PNG_SIGNATURE.to_vec();
        prefixed.extend_from_slice(b"<html><script>alert(1)</script></html>");
        refused(&prefixed, "IHDR");
        refused(&PNG_SIGNATURE, "IHDR");
        let mut long_ihdr = png(8, 8);
        long_ihdr[11] = 14;
        refused(&long_ihdr, "IHDR");
        let mut other_chunk = png(8, 8);
        other_chunk[12..16].copy_from_slice(b"IDAT");
        refused(&other_chunk, "IHDR");
        // Zero or too large a side.
        refused(&png(0, 10), "width or height");
        refused(&png(10, 0), "width or height");
        refused(&png(10, 1 << 31), "width or height");
        // Cut: no IEND at the end.
        let full = png(8, 8);
        refused(&full[..full.len() - 1], "IEND");
        refused(&full[..PNG_HEAD_BYTES], "IEND");
        let mut trailing = png(8, 8);
        trailing.extend_from_slice(b"<script>");
        refused(&trailing, "IEND");
    }

    #[test]
    fn svg_requires_utf8_and_an_svg_root() {
        svg_ok("<?xml version=\"1.0\"?>\n<svg xmlns=\"http://www.w3.org/2000/svg\"></svg>");
        svg_ok("<?xml version='1.0' encoding='UTF-8' standalone='no'?><svg/>");
        svg_ok("<svg xmlns=\"http://www.w3.org/2000/svg\" viewBox=\"0 0 10 10\"/>\n");
        svg_ok("\n  <!-- TableMax --><svg></svg><!-- end -->\n");
        svg_ok("<?xml version=\"1.0\" encoding = \"utf-8\" ?>\r\n<!-- a -->\r\n<svg>\r\n</svg>");
        svg_refused_with("<html><body></body></html>", "<html> is not an allowed element");
        svg_refused_with("<g></g>", "the root element is not <svg>");
        svg_refused_with("\u{FEFF}<svg/>", "byte order mark");
        let mut latin1 = b"<svg><text>caf".to_vec();
        latin1.extend_from_slice(&[0xE9, b'<', b'/']);
        latin1.extend_from_slice(b"text></svg>");
        let e = check_image(ImageFormat::Svg, &latin1).unwrap_err();
        assert!(e.message.contains("not valid UTF-8"), "{}", e.message);
        svg_refused_with("plain text", "text outside the <svg> element");
        svg_refused_with("   ", "there is no <svg> element");
        svg_refused_with("<svg>", "incomplete");
        svg_refused_with("<svg><g></svg>", "does not close the open element");
        svg_refused_with("<svg/><svg/>", "markup after the <svg> element");
        svg_refused_with("<svg/>trailing", "text outside the <svg> element");
        svg_refused_with("<SVG/>", "<SVG> is not an allowed element");
        svg_refused_with(" <?xml version=\"1.0\"?><svg/>", "processing instruction");
        svg_refused_with(
            "<?xml version=\"1.0\" encoding=\"UTF-16\"?><svg/>",
            "encoding other than UTF-8",
        );
        svg_refused_with("<?xml version=\"1.0\"<svg/>", "XML declaration is not closed");
        svg_refused_with(
            "<?xml version=\"1.0\" encoding=\"utf-16\" encoding=\"utf-8\"?><svg/>",
            "encoding other than UTF-8",
        );
        svg_refused_with(
            "<?xml version=\"1.0\" encoding=\"utf-8\" encoding=\"utf-8\"?><svg/>",
            "repeats an attribute",
        );
        svg_refused_with("<?xml version=\"1.0\" version=\"1.1\"?><svg/>", "repeats an attribute");
        svg_refused_with("<?xml version=\"1.0\" href=\"x\"?><svg/>", "malformed");
        svg_refused_with("<?xml version=1.0?><svg/>", "malformed");
        svg_refused_with("<?xml version=\"1.0?><svg/>", "malformed");
        svg_refused_with("<svg>\u{0}</svg>", "control character at byte 5");
        svg_refused_with("<svg>\u{1b}[31m</svg>", "control character");
        svg_refused_with("< svg/>", "malformed markup at byte 1");
        svg_refused_with("<svg x=1/>", "malformed markup");
        svg_refused_with("<svg x=\"1\"y=\"2\"/>", "malformed markup");
        svg_refused_with("<svg x=\"1/>", "malformed markup");
        let deep = format!("<svg>{}{}</svg>", "<g>".repeat(MAX_SVG_DEPTH), "</g>".repeat(MAX_SVG_DEPTH));
        svg_refused_with(&deep, "nested deeper than 64");
        let fits = format!(
            "<svg>{}{}</svg>",
            "<g>".repeat(MAX_SVG_DEPTH - 1),
            "</g>".repeat(MAX_SVG_DEPTH - 1)
        );
        svg_ok(&fits);
    }

    /// The image comes from our renderer, but the webview is the untrusted side: an SVG
    /// that could run, fetch or embed something is refused, in whatever case or encoding.
    #[test]
    fn svg_with_active_content_is_refused() {
        let cases: &[(&str, &str)] = &[
            // Scripts, in any case or with a prefix.
            ("<svg><script>alert(1)</script></svg>", "<script> is not an allowed element"),
            ("<svg><SCRIPT>alert(1)</SCRIPT></svg>", "<SCRIPT> is not an allowed element"),
            ("<svg><ScRiPt/></svg>", "<ScRiPt> is not an allowed element"),
            ("<svg><svg:script/></svg>", "<svg:script> is not an allowed element"),
            ("<svg><x:script xmlns:x=\"http://www.w3.org/1999/xhtml\"/></svg>", "<x:script>"),
            // Event handlers.
            ("<svg onload=\"alert(1)\"/>", "event handler attribute onload"),
            ("<svg><rect ONCLICK='x()'/></svg>", "event handler attribute ONCLICK"),
            ("<svg><g onMouseOver = \"x()\"></g></svg>", "event handler attribute onMouseOver"),
            // Embedding and linking elements.
            ("<svg><foreignObject><div/></foreignObject></svg>", "<foreignObject>"),
            ("<svg><foreignobject/></svg>", "<foreignobject>"),
            ("<svg><a href=\"javascript:alert(1)\"><text>x</text></a></svg>", "<a>"),
            ("<svg><use href=\"http://evil.example/x.svg#a\"/></svg>", "<use>"),
            ("<svg><image href=\"//evil.example/x.png\"/></svg>", "<image>"),
            ("<svg><style>@import url(http://evil.example/x.css);</style></svg>", "<style>"),
            ("<svg><set attributeName=\"href\" to=\"javascript:x()\"/></svg>", "<set>"),
            ("<svg><animate attributeName=\"href\" values=\"javascript:x()\"/></svg>", "<animate>"),
            ("<svg><iframe/></svg>", "<iframe>"),
            // Links and styles on allowed elements.
            ("<svg><rect href=\"#x\"/></svg>", "attribute href"),
            ("<svg><rect HREF=\"#x\"/></svg>", "attribute HREF"),
            ("<svg><rect xlink:href=\"http://x\"/></svg>", "attribute xlink:href"),
            ("<svg xmlns:xlink=\"http://www.w3.org/1999/xlink\"/>", "attribute xmlns:xlink"),
            ("<svg><rect style=\"fill:url(http://x)\"/></svg>", "attribute style"),
            ("<svg xml:base=\"http://evil.example/\"/>", "attribute xml:base"),
            // URLs and scripts in values, whatever the case or the white space.
            ("<svg><rect fill=\"url(http://evil.example/#p)\"/></svg>", "url("),
            ("<svg><rect fill=\"URL ( #p )\"/></svg>", "url("),
            ("<svg><rect filter=\"u\\72l(#f)\"/></svg>", "\\"),
            ("<svg><text font-family=\"x; @import 'y'\">a</text></svg>", "@import"),
            ("<svg><rect fill=\"JaVa\tScRiPt:x()\"/></svg>", "javascript:"),
            ("<svg><rect fill=\"java\nscript:x()\"/></svg>", "javascript:"),
            ("<svg><rect cursor=\"https://evil.example/c.cur\"/></svg>", "http"),
            ("<svg><rect mask=\"//evil.example/m\"/></svg>", "//"),
            ("<svg><rect fill=\"data:image/svg+xml,x\"/></svg>", "data:"),
            ("<svg><rect fill=\"expression(alert(1))\"/></svg>", "expression("),
            ("<svg><rect x=\"<script>\"/></svg>", "a < in an attribute value"),
            // CSS functions that take a URL as a string, and any quote in a value.
            ("<svg><rect mask=\"image-set('m.png' 1x)\"/></svg>", "image-set("),
            ("<svg><rect cursor=\"-webkit-image-set('c.png' 1x), auto\"/></svg>", "image-set("),
            ("<svg><rect mask=\"image-set(&quot;/etc/x.png&quot; 1x)\"/></svg>", "image-set("),
            ("<svg><rect fill=\"IMAGE ( 'w.png' )\"/></svg>", "image("),
            ("<svg><rect fill=\"cross-fade('a.png', 'b.png')\"/></svg>", "cross-fade("),
            ("<svg><rect fill=\"src('a.png')\"/></svg>", "src("),
            ("<svg><rect fill=\"element(#x)\"/></svg>", "element("),
            ("<svg><rect fill=\"paint(x)\"/></svg>", "paint("),
            ("<svg><rect mask=\"later-function('m.png')\"/></svg>", "holds a quote"),
            ("<svg><rect mask='later-function(\"m.png\")'/></svg>", "holds a quote"),
            ("<svg><rect mask=\"f(&quot;m.png&quot;)\"/></svg>", "holds a quote"),
            ("<svg><rect mask=\"f(&apos;m.png&apos;)\"/></svg>", "holds a quote"),
            ("<svg><text font-family=\"'Inter', sans-serif\">a</text></svg>", "holds a quote"),
            // Another namespace.
            ("<svg xmlns=\"http://www.w3.org/1999/xhtml\"/>", "namespace other than SVG's"),
            ("<svg xmlns=\"http://www.w3.org/2000/svg \"/>", "namespace other than SVG's"),
            // Entity-encoded markup or URLs: no character reference at all.
            ("<svg><text>&#x3c;script&#x3e;</text></svg>", "character reference"),
            ("<svg><text>&#60;script&#62;</text></svg>", "character reference"),
            ("<svg><rect fill=\"&#106;avascript:x()\"/></svg>", "character reference"),
            ("<svg><rect fill=\"java&#x73;cript:x()\"/></svg>", "character reference"),
            ("<svg><text>&nbsp;</text></svg>", "character reference"),
            ("<svg><text>&amp</text></svg>", "character reference"),
            // DOCTYPE (internal subset, entity definitions), CDATA, other declarations.
            (
                "<!DOCTYPE svg [<!ENTITY x \"<script>alert(1)</script>\">]><svg>&x;</svg>",
                "DOCTYPE, CDATA section or other declaration",
            ),
            ("<!doctype svg><svg/>", "DOCTYPE"),
            ("<svg><![CDATA[<script>alert(1)</script>]]></svg>", "CDATA"),
            ("<svg><!ENTITY x \"y\"></svg>", "declaration"),
            // Processing instructions other than the XML declaration.
            ("<?xml-stylesheet href=\"http://evil.example/x.css\"?><svg/>", "processing instruction"),
            ("<svg><?php echo 1; ?></svg>", "processing instruction"),
            // Comments another parser could end early.
            ("<svg><!--><script>alert(1)</script>--></svg>", "comment holding"),
            ("<svg><!-- a -- b --></svg>", "comment holding"),
            ("<svg><!-- a ---></svg>", "comment holding"),
            ("<svg><!-- never closed </svg>", "comment is not closed"),
            // Markup after the root.
            ("<svg/><script>alert(1)</script>", "<script> is not an allowed element"),
        ];
        for (svg, part) in cases {
            svg_refused_with(svg, part);
        }
    }

    /// What Task 14 draws passes: table and column names are text, escaped with the
    /// predefined entities, and text may say anything.
    #[test]
    fn svg_drawn_by_the_diagram_is_accepted() {
        svg_ok(
            "<?xml version=\"1.0\" encoding=\"UTF-8\"?>\n\
             <svg xmlns=\"http://www.w3.org/2000/svg\" viewBox=\"0 0 400 300\" width=\"400\" \
             height=\"300\" font-family=\"Inter, system-ui, sans-serif\">\n\
             <title>public — diagram</title>\n\
             <rect x=\"0\" y=\"0\" width=\"400\" height=\"300\" fill=\"#1e1e1e\"/>\n\
             <g fill=\"none\" stroke=\"#8a8a8a\" stroke-width=\"1.5\">\
             <path d=\"M160 40 C200 40 200 120 240 120\"/><path d=\"M236 116 L244 120 L236 124\"/></g>\n\
             <g><rect x=\"10\" y=\"10\" width=\"160\" height=\"68\" rx=\"4\" fill=\"#2a2a2a\" stroke=\"#555\"/>\
             <text x=\"20\" y=\"30\" font-weight=\"600\" fill=\"#eee\" xml:space=\"preserve\">a&lt;b&gt;&amp;&quot;c&quot; d&apos;e</text>\
             <text x=\"20\" y=\"50\"><tspan>href</tspan> <tspan fill=\"#999\">text</tspan></text>\
             <text x=\"20\" y=\"70\">javascript: onload= url( http://example.com //x @import \u{FFFD}</text></g>\n\
             <line x1=\"0\" y1=\"0\" x2=\"1\" y2=\"1\" stroke=\"#fff\"/><circle cx=\"1\" cy=\"1\" r=\"2\"/>\
             <polyline points=\"0,0 1,1\"/><polygon points=\"0,0 1,1 1,0\"/><ellipse cx=\"1\" cy=\"1\" rx=\"1\" ry=\"2\"/>\
             <desc>Échelle 1, 日本語</desc>\n\
             </svg>\n",
        );
    }

    /// What would make the written file invalid XML, whatever it draws.
    #[test]
    fn svg_that_is_not_valid_xml_is_refused() {
        let svg = |inner: &str| {
            format!("<svg xmlns=\"http://www.w3.org/2000/svg\">{inner}</svg>")
        };
        svg_refused_with(&svg("<text>a]]>b</text>"), "]]>");
        svg_ok(&svg("<text>a]] b ]> c</text>"));
        svg_refused_with(&svg("<text>a\u{FFFE}b</text>"), "not allowed in XML");
        svg_refused_with(&svg("<text>a\u{FFFF}b</text>"), "not allowed in XML");
        svg_ok(&svg("<text>a\u{FFFD}b</text>"));
        svg_refused_with(
            "<svg xmlns=\"http://www.w3.org/2000/svg\" width=\"1\" width=\"2\"/>",
            "repeats the attribute",
        );
        svg_refused_with(&svg("<rect x=\"1\" y=\"2\" x=\"3\"/>"), "repeats the attribute");
        svg_ok(&svg("<rect x=\"1\" y=\"2\"/><rect x=\"1\" y=\"2\"/>"));
    }

    #[test]
    fn too_large_or_empty_is_refused() {
        for f in [ImageFormat::Png, ImageFormat::Svg] {
            let e = check_image(f, b"").unwrap_err();
            assert_eq!((e.kind, e.message.as_str()), (ErrorKind::Invalid, "the image is empty"));
            // Zeroed pages are not touched: only the length is read.
            let huge = vec![0u8; MAX_IMAGE_BYTES + 1];
            let e = check_image(f, &huge).unwrap_err();
            assert_eq!(e.kind, ErrorKind::Invalid);
            assert_eq!(e.message, "the image is larger than 256 MiB");
        }
        assert_eq!(MAX_IMAGE_BYTES, 256 * 1024 * 1024);
        // Exactly the limit is accepted.
        let mut max = vec![0u8; MAX_IMAGE_BYTES];
        let small = png(4, 4);
        let head = small.len() - PNG_IEND.len();
        max[..head].copy_from_slice(&small[..head]);
        max[MAX_IMAGE_BYTES - PNG_IEND.len()..].copy_from_slice(&PNG_IEND);
        assert_eq!(kind_of(check_image(ImageFormat::Png, &max)), None);
    }

    #[test]
    fn missing_or_unknown_headers_are_invalid() {
        let ok = parse_headers(&headers(&[(FORMAT_HEADER, "svg"), (NAME_HEADER, "shop-diagram")]));
        assert_eq!(ok.unwrap(), (ImageFormat::Svg, "shop-diagram".to_owned()));
        // Header names do not depend on case (HTTP), values do.
        let ok = parse_headers(&headers(&[("X-TableMax-Format", "png"), ("X-TABLEMAX-NAME", "a")]));
        assert_eq!(ok.unwrap(), (ImageFormat::Png, "a".to_owned()));
        let refused = |pairs: &[(&str, &str)], message: &str| {
            let e = parse_headers(&headers(pairs)).unwrap_err();
            assert_eq!(e.kind, ErrorKind::Invalid, "{pairs:?}");
            assert_eq!(e.message, message, "{pairs:?}");
        };
        refused(&[(NAME_HEADER, "x")], "the x-tablemax-format header is missing");
        refused(&[(FORMAT_HEADER, "png")], "the x-tablemax-name header is missing");
        refused(&[], "the x-tablemax-format header is missing");
        let unknown = "unknown image format: expected png or svg";
        for f in ["", "PNG", "jpeg", "png,svg", "image/png", "svg+xml"] {
            refused(&[(FORMAT_HEADER, f), (NAME_HEADER, "x")], unknown);
        }
        refused(
            &[(FORMAT_HEADER, "png "), (NAME_HEADER, "x")],
            "the x-tablemax-format header must be percent-encoded visible ASCII",
        );
        refused(
            &[(FORMAT_HEADER, "png"), (FORMAT_HEADER, "svg"), (NAME_HEADER, "x")],
            "the x-tablemax-format header is repeated",
        );
        refused(
            &[(FORMAT_HEADER, "png"), (NAME_HEADER, "a"), (NAME_HEADER, "b")],
            "the x-tablemax-name header is repeated",
        );
        let long = "p".repeat(17);
        refused(
            &[(FORMAT_HEADER, long.as_str()), (NAME_HEADER, "x")],
            "the x-tablemax-format header is longer than 16 bytes",
        );
    }

    #[test]
    fn name_header_percent_decoding_is_strict() {
        let name = |v: &[u8]| {
            let mut h = headers(&[(FORMAT_HEADER, "png")]);
            h.insert(NAME_HEADER, HeaderValue::from_bytes(v).unwrap());
            parse_headers(&h).map(|(_, n)| n)
        };
        let decoded = |v: &str| name(v.as_bytes()).unwrap();
        assert_eq!(decoded("caf%C3%A9%20%E6%97%A5%F0%9F%98%80"), "café 日😀");
        assert_eq!(decoded("a%2fb%2Fc"), "a/b/c");
        assert_eq!(decoded("a+b~*'()!-_."), "a+b~*'()!-_.");
        assert_eq!(decoded(""), "");
        let refused = |v: &[u8], message: &str| {
            let e = name(v).unwrap_err();
            assert_eq!(e.kind, ErrorKind::Invalid, "{v:?}");
            assert_eq!(e.message, message, "{v:?}");
        };
        let bad_encoding = "the x-tablemax-name header is not valid percent-encoding";
        for v in ["%", "%4", "%G0", "a%2", "%+1", "%-1", "%%41"] {
            refused(v.as_bytes(), bad_encoding);
        }
        let not_utf8 = "the x-tablemax-name header does not decode to UTF-8 text";
        for v in ["%C3", "%E9t%E9", "%FF", "%C0%AF", "%ED%A0%80"] {
            refused(v.as_bytes(), not_utf8);
        }
        refused(b"a%00b", "the image name contains a NUL character");
        let not_ascii = "the x-tablemax-name header must be percent-encoded visible ASCII";
        let not_visible: [&[u8]; 4] = ["café".as_bytes(), b"a b", b"a\tb", &[0xE9]];
        for v in not_visible {
            refused(v, not_ascii);
        }
        let longest = "%41".repeat(MAX_NAME_HEADER_BYTES / 3) + "AB";
        assert_eq!(longest.len(), MAX_NAME_HEADER_BYTES);
        assert!(name(longest.as_bytes()).is_ok());
        refused(
            format!("{longest}C").as_bytes(),
            "the x-tablemax-name header is longer than 2048 bytes",
        );
        // 120 characters of 4 bytes, each byte percent-encoded, fit.
        assert!(name("%F0%9F%98%80".repeat(120).as_bytes()).is_ok());
    }

    #[test]
    fn raw_body_required() {
        assert_eq!(raw_body(&InvokeBody::Raw(vec![1, 2])).unwrap(), &[1, 2]);
        assert_eq!(raw_body(&InvokeBody::Raw(Vec::new())).unwrap(), &[] as &[u8]);
        for json in [
            serde_json::json!([137, 80, 78, 71]),
            serde_json::json!({"bytes": [1]}),
            serde_json::json!({}),
        ] {
            let e = raw_body(&InvokeBody::Json(json)).unwrap_err();
            assert_eq!(e.kind, ErrorKind::Invalid);
            assert_eq!(e.message, "the image must be sent as raw bytes, not as JSON");
        }
    }

    #[test]
    fn name_header_is_percent_decoded_and_sanitized() {
        let (format, stem) = parse_headers(&headers(&[
            (FORMAT_HEADER, "png"),
            (NAME_HEADER, "public%2F..%2Fx"),
        ]))
        .unwrap();
        assert_eq!(stem, "public/../x");
        let name = suggested_name(&stem, format.save_kind());
        assert_eq!(name, "public_.._x.png");
        let cases = [
            ("..%2F..%2F.ssh%2Fauthorized_keys", ImageFormat::Svg, "_._.._.ssh_authorized_keys.svg"),
            ("%2Fetc%2Fcron.d%2Fx", ImageFormat::Png, "_etc_cron.d_x.png"),
            ("C%3A%5CUsers%5Cx", ImageFormat::Png, "C__Users_x.png"),
            ("x.svg", ImageFormat::Png, "x.svg.png"),
            ("run.exe", ImageFormat::Svg, "run.exe.svg"),
            ("evil.desktop", ImageFormat::Png, "evil.desktop.png"),
            ("page.html", ImageFormat::Svg, "page.html.svg"),
            ("CON", ImageFormat::Png, "_CON.png"),
            ("a%0Ab%09c", ImageFormat::Png, "a_b_c.png"),
            ("x%E2%80%AEgnp.exe", ImageFormat::Png, "xgnp.exe.png"),
            (".bashrc", ImageFormat::Svg, "_bashrc.svg"),
            ("", ImageFormat::Svg, "export.svg"),
        ];
        for (header, f, expected) in cases {
            let format = if f == ImageFormat::Png { "png" } else { "svg" };
            let (f, stem) =
                parse_headers(&headers(&[(FORMAT_HEADER, format), (NAME_HEADER, header)])).unwrap();
            let name = suggested_name(&stem, f.save_kind());
            assert_eq!(name, expected, "{header}");
            assert_eq!(Path::new(&name).components().count(), 1, "{header}");
        }
    }

    /// A `pick` that counts its calls and answers `answer`.
    fn pick_counting(
        calls: Arc<AtomicUsize>,
        seen: Arc<Mutex<Option<(SaveKind, String)>>>,
        answer: Option<PathBuf>,
    ) -> impl FnOnce(SaveKind, String) -> std::future::Ready<AppResult<Option<PathBuf>>> {
        move |kind, stem| {
            calls.fetch_add(1, SeqCst);
            *seen.lock().unwrap() = Some((kind, stem));
            std::future::ready(Ok(answer))
        }
    }

    fn names(dir: &Path) -> Vec<String> {
        let mut v: Vec<String> = std::fs::read_dir(dir)
            .unwrap()
            .map(|e| e.unwrap().file_name().to_string_lossy().into_owned())
            .collect();
        v.sort();
        v
    }

    #[tokio::test]
    async fn checked_before_the_dialog_opens() {
        let dir = tempfile::tempdir().unwrap();
        let refused: Vec<(ImageFormat, Vec<u8>)> = vec![
            (ImageFormat::Png, Vec::new()),
            (ImageFormat::Png, b"<svg/>".to_vec()),
            (ImageFormat::Svg, png(4, 4)),
            (ImageFormat::Svg, b"<svg><script>alert(1)</script></svg>".to_vec()),
            (ImageFormat::Svg, b"<html/>".to_vec()),
        ];
        for (f, bytes) in refused {
            let calls = Arc::new(AtomicUsize::new(0));
            let seen = Arc::new(Mutex::new(None));
            let pick = pick_counting(calls.clone(), seen, Some(dir.path().join("x")));
            let e = save_image(f, "x", bytes, pick).await.unwrap_err();
            assert_eq!(e.kind, ErrorKind::Invalid);
            assert_eq!(calls.load(SeqCst), 0, "no dialog for a refused image");
        }
        assert!(names(dir.path()).is_empty());
    }

    #[tokio::test]
    async fn cancelled_dialog_writes_nothing() {
        let dir = tempfile::tempdir().unwrap();
        let calls = Arc::new(AtomicUsize::new(0));
        let seen = Arc::new(Mutex::new(None));
        let pick = pick_counting(calls.clone(), seen.clone(), None);
        let saved = save_image(ImageFormat::Png, "shop-diagram", png(2, 2), pick).await;
        assert_eq!(saved.unwrap(), None);
        assert_eq!(calls.load(SeqCst), 1);
        assert_eq!(
            seen.lock().unwrap().clone(),
            Some((SaveKind::Png, "shop-diagram".to_owned()))
        );
        assert!(names(dir.path()).is_empty());
    }

    /// Saves `bytes` as `f` where `pick` answers `chosen` (in `dir`).
    async fn save_to(dir: &Path, f: ImageFormat, chosen: &str, bytes: Vec<u8>) -> AppResult<Option<SavedFile>> {
        let pick = pick_counting(Arc::default(), Arc::default(), Some(dir.join(chosen)));
        save_image(f, "x", bytes, pick).await
    }

    #[tokio::test]
    async fn saves_the_bytes_where_the_dialog_says() {
        let dir = tempfile::tempdir().unwrap();
        let svg = b"<svg xmlns=\"http://www.w3.org/2000/svg\"><title>t</title></svg>".to_vec();
        let image = png(2, 2);
        let calls = Arc::new(AtomicUsize::new(0));
        let seen = Arc::new(Mutex::new(None));
        let pick = pick_counting(calls, seen.clone(), Some(dir.path().join("orders.svg")));
        let saved = save_image(ImageFormat::Svg, "orders-neighbours", svg.clone(), pick)
            .await
            .unwrap();
        fn saved_as(name: &str, bytes: &[u8]) -> Option<SavedFile> {
            Some(SavedFile {
                file_name: name.into(),
                bytes: bytes.len() as u64,
            })
        }
        assert_eq!(saved, saved_as("orders.svg", &svg));
        assert_eq!(seen.lock().unwrap().clone().unwrap().0, SaveKind::Svg);
        assert_eq!(std::fs::read(dir.path().join("orders.svg")).unwrap(), svg);

        // The extension of the format, in any case, is kept as typed.
        let saved = save_to(dir.path(), ImageFormat::Png, "Shop.PNG", image.clone()).await;
        assert_eq!(saved.unwrap(), saved_as("Shop.PNG", &image));
        // Another extension, or none: the format's is added, for both formats.
        for (f, chosen, written, bytes) in [
            (ImageFormat::Png, "page.html", "page.html.png", &image),
            (ImageFormat::Png, "diagram", "diagram.png", &image),
            (ImageFormat::Png, "x.svg", "x.svg.png", &image),
            (ImageFormat::Svg, "page.HTML", "page.HTML.svg", &svg),
            (ImageFormat::Svg, "my diagram.image", "my diagram.image.svg", &svg),
            (ImageFormat::Svg, "x.png", "x.png.svg", &svg),
        ] {
            let saved = save_to(dir.path(), f, chosen, bytes.clone()).await.unwrap();
            assert_eq!(saved, saved_as(written, bytes), "{chosen}");
            assert_eq!(&std::fs::read(dir.path().join(written)).unwrap(), bytes, "{chosen}");
            assert!(!dir.path().join(chosen).exists(), "{chosen}");
        }
        assert_eq!(
            names(dir.path()),
            vec![
                "Shop.PNG",
                "diagram.png",
                "my diagram.image.svg",
                "orders.svg",
                "page.HTML.svg",
                "page.html.png",
                "x.png.svg",
                "x.svg.png",
            ],
            "no part left"
        );

        // The dialog asked about replacing `orders.svg`: replaced. It never showed
        // `page.html.png`: kept, and the save fails.
        let newer = b"<svg><desc>2</desc></svg>".to_vec();
        save_to(dir.path(), ImageFormat::Svg, "orders.svg", newer.clone()).await.unwrap();
        assert_eq!(std::fs::read(dir.path().join("orders.svg")).unwrap(), newer);
        let e = save_to(dir.path(), ImageFormat::Png, "page.html", png(3, 3)).await.unwrap_err();
        assert_eq!(e.kind, ErrorKind::Io);
        assert_eq!(e.message, "could not save the file: page.html.png already exists, it was kept");
        assert_eq!(std::fs::read(dir.path().join("page.html.png")).unwrap(), image);
        assert!(!dir.path().join("page.html").exists());

        // A write that fails reports `Io` and leaves no part.
        let e = save_to(dir.path(), ImageFormat::Png, "gone/x.png", png(2, 2)).await.unwrap_err();
        assert_eq!(e.kind, ErrorKind::Io);
        assert_eq!(names(dir.path()).len(), 8);
    }

    #[tokio::test]
    async fn one_dialog_at_a_time_per_window() {
        let dialogs = Arc::new(OpenDialogs::new());
        let opened = Arc::new(AtomicUsize::new(0));
        let (release, released) = tokio::sync::oneshot::channel::<()>();
        // The first save's dialog stays open until `release`.
        let first = {
            let (dialogs, opened) = (dialogs.clone(), opened.clone());
            tokio::spawn(async move {
                let pick = |_, _| async move {
                    let _open = dialogs.open("main")?;
                    opened.fetch_add(1, SeqCst);
                    let _ = released.await;
                    Ok::<_, AppError>(None)
                };
                save_image(ImageFormat::Png, "a", png(2, 2), pick).await
            })
        };
        while opened.load(SeqCst) == 0 {
            tokio::task::yield_now().await;
        }
        // A second one in the same window is refused without a dialog.
        let pick = |_, _| async {
            let _open = dialogs.open("main")?;
            opened.fetch_add(1, SeqCst);
            Ok::<_, AppError>(None)
        };
        let e = save_image(ImageFormat::Png, "b", png(2, 2), pick).await.unwrap_err();
        assert_eq!(e.kind, ErrorKind::Invalid);
        assert_eq!(e.message, "a save dialog is already open in this window");
        assert_eq!(opened.load(SeqCst), 1);
        // Another window may open its own.
        let other = dialogs.open("window-2").unwrap();
        drop(other);
        release.send(()).unwrap();
        assert_eq!(first.await.unwrap().unwrap(), None);
        // Closed: the window may open one again.
        drop(dialogs.open("main").unwrap());
    }

    #[test]
    fn saved_file_serde_shape() {
        let saved = SavedFile {
            file_name: "shop-diagram.png".into(),
            bytes: 1234,
        };
        assert_eq!(
            serde_json::to_value(saved).unwrap(),
            serde_json::json!({"fileName": "shop-diagram.png", "bytes": 1234})
        );
        assert_eq!(serde_json::to_value(ImageFormat::Png).unwrap(), "png");
        assert_eq!(serde_json::to_value(ImageFormat::Svg).unwrap(), "svg");
    }
}
