//! Test-only model of ClickHouse's own lexer: a line-by-line port of
//! `src/Parsers/Lexer.cpp` (`Lexer::nextTokenImpl`, branch `25.8` of the ClickHouse
//! repository), with `isNumberSeparator` and `skipWhitespacesUTF8` of
//! `src/Common/StringUtils.h`. It answers the question the classifier must never get
//! wrong: where the server sees code, and where it sees a comment, a string or a quoted
//! name. Token kinds the classifier does not care about (operators) are one `Punct`.
//!
//! Newer servers (master, Dec 2026) add `~`, `~*`, `!~`, `!~*` and `|>` as operators:
//! texts that 25.8 refuses as errors, code in both. Nothing else differs.

/// The token kinds of the server's lexer, as far as the classifier needs them.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum T {
    Whitespace,
    Comment,
    BareWord,
    Number,
    /// `'…'`, `x'…'`, `b'…'`, `‘…’`.
    StringLiteral,
    /// `$tag$…$tag$`.
    HereDoc,
    /// `` `…` ``, `"…"`, `“…”`.
    QuotedIdentifier,
    Semicolon,
    Open,
    Close,
    CloseSquare,
    Dot,
    /// Any other operator or separator.
    Punct,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) struct Token {
    pub kind: T,
    pub start: usize,
    pub end: usize,
}

/// The server's tokens of `text`, whitespace and comments included; `Err` with the tokens
/// before it at the first error token (the server then refuses the whole query: a
/// lexical error fails the parse).
pub(super) fn tokens(text: &[u8]) -> Result<Vec<Token>, Vec<Token>> {
    let mut out = Vec::new();
    let mut pos = 0;
    let mut prev = None;
    while pos < text.len() {
        match next(text, pos, prev) {
            Some((kind, end)) => {
                out.push(Token {
                    kind,
                    start: pos,
                    end,
                });
                if !matches!(kind, T::Whitespace | T::Comment) {
                    prev = Some(kind);
                }
                pos = end;
            }
            None => return Err(out),
        }
    }
    Ok(out)
}

fn is_word(c: u8) -> bool {
    c.is_ascii_alphanumeric() || c == b'_'
}

fn is_ws(c: u8) -> bool {
    matches!(c, b' ' | b'\t' | b'\n' | b'\r' | 0x0c | 0x0b)
}

fn is_digit(c: u8, hex: bool) -> bool {
    if hex {
        c.is_ascii_hexdigit()
    } else {
        c.is_ascii_digit()
    }
}

/// `isNumberSeparator`: a `_` between two digits of the same block.
fn is_separator(start_of_block: bool, hex: bool, b: &[u8], pos: usize) -> bool {
    if b[pos] != b'_' || start_of_block {
        return false;
    }
    if pos + 1 < b.len() && !is_digit(b[pos + 1], hex) {
        return false;
    }
    pos + 1 != b.len()
}

/// `skipWhitespacesUTF8`.
fn skip_whitespace_utf8(b: &[u8], mut pos: usize) -> usize {
    let end = b.len();
    while pos < end {
        if is_ws(b[pos]) {
            pos += 1;
        } else if pos + 1 < end && b[pos] == 0xC2 && (b[pos + 1] == 0x85 || b[pos + 1] == 0xA0) {
            pos += 2;
        } else if pos + 2 < end
            && ((b[pos] == 0xE1 && b[pos + 1] == 0xA0 && b[pos + 2] == 0x8E)
                || (b[pos] == 0xE2
                    && ((b[pos + 1] == 0x80
                        && ((0x80..=0x8A).contains(&b[pos + 2])
                            || (0xA8..=0xA9).contains(&b[pos + 2])
                            || (0x8B..=0x8D).contains(&b[pos + 2])
                            || b[pos + 2] == 0xAF))
                        || (b[pos + 1] == 0x81 && (b[pos + 2] == 0x9F || b[pos + 2] == 0xA0))))
                || (b[pos] == 0xE3 && b[pos + 1] == 0x80 && b[pos + 2] == 0x80)
                || (b[pos] == 0xEF && b[pos + 1] == 0xBB && b[pos + 2] == 0xBF))
        {
            pos += 3;
        } else {
            break;
        }
    }
    pos
}

/// `quotedString<quote>`: `None` when not closed.
fn quoted(b: &[u8], mut pos: usize, quote: u8) -> Option<usize> {
    pos += 1;
    loop {
        while pos < b.len() && b[pos] != quote && b[pos] != b'\\' {
            pos += 1;
        }
        if pos >= b.len() {
            return None;
        }
        if b[pos] == quote {
            pos += 1;
            if pos < b.len() && b[pos] == quote {
                pos += 1;
                continue;
            }
            return Some(pos);
        }
        pos += 1;
        if pos >= b.len() {
            return None;
        }
        pos += 1;
    }
}

/// `comment_until_end_of_line`: the comment stops before the line feed.
fn line_comment(b: &[u8], pos: usize) -> usize {
    b[pos..]
        .iter()
        .position(|&c| c == b'\n')
        .map_or(b.len(), |k| pos + k)
}

/// One token starting at `pos` (`prev`: the last significant one): its kind and end, or
/// `None` for an error token.
fn next(b: &[u8], mut pos: usize, prev: Option<T>) -> Option<(T, usize)> {
    let end = b.len();
    let begin = pos;
    let c = b[pos];
    let one = |k: T| Some((k, begin + 1));
    match c {
        b' ' | b'\t' | b'\n' | b'\r' | 0x0c | 0x0b => {
            pos += 1;
            while pos < end && is_ws(b[pos]) {
                pos += 1;
            }
            Some((T::Whitespace, pos))
        }
        b'0'..=b'9' => {
            if prev == Some(T::Dot) {
                pos += 1;
                while pos < end && (b[pos].is_ascii_digit() || is_separator(false, false, b, pos)) {
                    pos += 1;
                }
            } else {
                let mut start_of_block = false;
                let mut hex = false;
                if pos + 2 < end
                    && b[pos] == b'0'
                    && matches!(b[pos + 1], b'x' | b'b' | b'X' | b'B')
                {
                    let mut valid = false;
                    if matches!(b[pos + 1], b'x' | b'X') {
                        if b[pos + 2].is_ascii_hexdigit() {
                            hex = true;
                            valid = true;
                        }
                    } else if b[pos + 2] == b'0' || b[pos + 2] == b'1' {
                        valid = true;
                    }
                    if valid {
                        pos += 2;
                        start_of_block = true;
                    } else {
                        pos += 1;
                    }
                } else {
                    pos += 1;
                }
                while pos < end
                    && (is_digit(b[pos], hex) || is_separator(start_of_block, hex, b, pos))
                {
                    pos += 1;
                    start_of_block = false;
                }
                if pos < end && b[pos] == b'.' {
                    start_of_block = true;
                    pos += 1;
                    while pos < end
                        && (is_digit(b[pos], hex) || is_separator(start_of_block, hex, b, pos))
                    {
                        pos += 1;
                        start_of_block = false;
                    }
                }
                let exponent = if hex {
                    matches!(b.get(pos), Some(b'p' | b'P'))
                } else {
                    matches!(b.get(pos), Some(b'e' | b'E'))
                };
                if pos + 1 < end && exponent {
                    start_of_block = true;
                    pos += 1;
                    if pos + 1 < end && (b[pos] == b'-' || b[pos] == b'+') {
                        pos += 1;
                    }
                    while pos < end
                        && (b[pos].is_ascii_digit() || is_separator(start_of_block, false, b, pos))
                    {
                        pos += 1;
                        start_of_block = false;
                    }
                }
            }
            if pos < end && is_word(b[pos]) {
                pos += 1;
                while pos < end && is_word(b[pos]) {
                    pos += 1;
                }
                if b[begin..pos].iter().any(|&c| !is_word(c) && c != b'$') {
                    return None;
                }
                return Some((T::BareWord, pos));
            }
            Some((T::Number, pos))
        }
        b'\'' => quoted(b, pos, b'\'').map(|e| (T::StringLiteral, e)),
        b'"' | b'`' => quoted(b, pos, c).map(|e| (T::QuotedIdentifier, e)),
        b'(' => one(T::Open),
        b')' => one(T::Close),
        b']' => one(T::CloseSquare),
        b'[' | b'{' | b'}' | b',' => one(T::Punct),
        b';' => one(T::Semicolon),
        b'.' => {
            let digit_follows = pos + 1 < end && b[pos + 1].is_ascii_digit();
            if pos > 0
                && (!digit_follows
                    || matches!(
                        prev,
                        Some(
                            T::Close
                                | T::CloseSquare
                                | T::BareWord
                                | T::QuotedIdentifier
                                | T::Number
                        )
                    ))
            {
                return one(T::Dot);
            }
            let mut start_of_block = true;
            pos += 1;
            while pos < end
                && (b[pos].is_ascii_digit() || is_separator(start_of_block, false, b, pos))
            {
                pos += 1;
                start_of_block = false;
            }
            if pos + 1 < end && (b[pos] == b'e' || b[pos] == b'E') {
                start_of_block = true;
                pos += 1;
                if pos + 1 < end && (b[pos] == b'-' || b[pos] == b'+') {
                    pos += 1;
                }
                while pos < end
                    && (b[pos].is_ascii_digit() || is_separator(start_of_block, false, b, pos))
                {
                    pos += 1;
                    start_of_block = false;
                }
            }
            Some((T::Number, pos))
        }
        b'+' | b'*' | b'%' | b'?' | b'^' => one(T::Punct),
        b'-' => {
            pos += 1;
            if pos < end && b[pos] == b'>' {
                return Some((T::Punct, pos + 1));
            }
            if pos < end && b[pos] == b'-' {
                return Some((T::Comment, line_comment(b, pos + 1)));
            }
            Some((T::Punct, pos))
        }
        b'/' => {
            pos += 1;
            if pos < end && b[pos] == b'/' {
                return Some((T::Comment, line_comment(b, pos + 1)));
            }
            if pos < end && b[pos] == b'*' {
                pos += 1;
                let mut nesting = 1usize;
                while pos + 2 <= end {
                    if b[pos] == b'/' && b[pos + 1] == b'*' {
                        pos += 2;
                        nesting += 1;
                    } else if b[pos] == b'*' && b[pos + 1] == b'/' {
                        pos += 2;
                        nesting -= 1;
                        if nesting == 0 {
                            return Some((T::Comment, pos));
                        }
                    } else {
                        pos += 1;
                    }
                }
                return None;
            }
            Some((T::Punct, pos))
        }
        b'#' => {
            pos += 1;
            if pos < end && (b[pos] == b' ' || b[pos] == b'!') {
                return Some((T::Comment, line_comment(b, pos)));
            }
            None
        }
        b'=' => {
            pos += 1;
            if pos < end && b[pos] == b'=' {
                pos += 1;
            }
            Some((T::Punct, pos))
        }
        // 25.8: `!=` only.
        b'!' => (pos + 1 < end && b[pos + 1] == b'=').then_some((T::Punct, pos + 2)),
        b'<' => {
            pos += 1;
            if pos + 1 < end && b[pos] == b'=' && b[pos + 1] == b'>' {
                return Some((T::Punct, pos + 2));
            }
            if pos < end && (b[pos] == b'=' || b[pos] == b'>') {
                return Some((T::Punct, pos + 1));
            }
            Some((T::Punct, pos))
        }
        b'>' | b':' | b'|' | b'@' => {
            // `>=`, `::`, `||`, `@@`.
            let second = match c {
                b'>' => b'=',
                b':' => b':',
                b'|' => b'|',
                _ => b'@',
            };
            pos += 1;
            if pos < end && b[pos] == second {
                pos += 1;
            }
            Some((T::Punct, pos))
        }
        // `\G`, the vertical delimiter; any other backslash is an error.
        b'\\' => (pos + 1 < end && b[pos + 1] == b'G').then_some((T::Punct, pos + 2)),
        _ => {
            if c == 0xE2 {
                if pos + 3 <= end && b[pos + 1] == 0x88 && b[pos + 2] == 0x92 {
                    // U+2212, the mathematical minus.
                    return Some((T::Punct, pos + 3));
                }
                if pos + 5 < end && b[pos + 1] == 0x80 && (b[pos + 2] == 0x98 || b[pos + 2] == 0x9C)
                {
                    let close = b[pos + 2] + 1;
                    let kind = if b[pos + 2] == 0x98 {
                        T::StringLiteral
                    } else {
                        T::QuotedIdentifier
                    };
                    pos += 3;
                    loop {
                        while pos < end && b[pos] != 0xE2 {
                            pos += 1;
                        }
                        if pos + 2 >= end {
                            return None;
                        }
                        if b[pos + 1] == 0x80 && b[pos + 2] == close {
                            return Some((kind, pos + 3));
                        }
                        pos += 1;
                    }
                }
            }
            if c == b'$' {
                if let Some(k) = b[pos + 1..].iter().position(|&x| x == b'$') {
                    let tag_end = pos + 1 + k;
                    if b[pos + 1..tag_end].iter().all(|&x| is_word(x)) {
                        let delim = &b[pos..=tag_end];
                        if let Some(m) = b[tag_end + 1..]
                            .windows(delim.len())
                            .position(|w| w == delim)
                        {
                            return Some((T::HereDoc, tag_end + 1 + m + delim.len()));
                        }
                    }
                }
                if (pos + 1 < end && !is_word(b[pos + 1])) || pos + 1 == end {
                    return one(T::Punct);
                }
            }
            if pos + 2 < end && b[pos + 1] == b'\'' && matches!(c, b'x' | b'b' | b'X' | b'B') {
                let hex = matches!(c, b'x' | b'X');
                pos += 2;
                while pos < end
                    && (if hex {
                        b[pos].is_ascii_hexdigit()
                    } else {
                        b[pos] == b'0' || b[pos] == b'1'
                    })
                {
                    pos += 1;
                }
                if pos >= end || b[pos] != b'\'' {
                    return None;
                }
                return Some((T::StringLiteral, pos + 1));
            }
            if is_word(c) || c == b'$' {
                pos += 1;
                while pos < end && (is_word(b[pos]) || b[pos] == b'$') {
                    pos += 1;
                }
                return Some((T::BareWord, pos));
            }
            let skipped = skip_whitespace_utf8(b, pos);
            if skipped > begin {
                return Some((T::Whitespace, skipped));
            }
            None
        }
    }
}
