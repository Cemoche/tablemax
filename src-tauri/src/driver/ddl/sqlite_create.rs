//! Reader and rewriter of a SQLite `CREATE TABLE` statement (the text of
//! `sqlite_schema.sql`), so that a table rebuild (`ddl::sqlite`) rewrites only the columns
//! it changes and copies everything else byte for byte.
//!
//! The text comes from the user's database file, written by any tool. The reader is total:
//! it never panics and always ends, whatever the input, and it refuses (`Invalid`, "cannot
//! read this CREATE TABLE: …") every definition it does not fully understand. A rebuild
//! from a misread definition would destroy the table; a refused one changes nothing.
//!
//! It splits the text into SQLite's tokens (bare and quoted identifiers `"x"`, `[x]`,
//! `` `x` ``, strings `'x'`, blobs `x'00'`, numbers, `--` and `/* */` comments), cuts the
//! column list at its top-level commas, and reads each element with SQLite's grammar for a
//! column definition or a table constraint. Untouched elements keep their exact text, with
//! their comments and layout; an edited column is written again from its parts (name, type,
//! constraints), each part keeping its original text.

use std::borrow::Cow;

use crate::driver::Dialect;
use crate::driver::sql::quote_ident;
use crate::error::{AppError, AppResult, ErrorKind};

/// A `CREATE TABLE` statement cut into the parts a rebuild rewrites:
/// `render(&ct.name_sql)` gives back the text read, byte for byte.
#[derive(Debug, Clone, PartialEq)]
pub struct CreateTable {
    /// Everything before the table name, as written: `CREATE TABLE ` (with `TEMP`,
    /// `IF NOT EXISTS` and comments when the text has them).
    pub before_name: String,
    /// The table name as written, with its schema qualifier when the text has one
    /// (`t`, `"t"`, `main.[t]`): what [`CreateTable::render`] replaces.
    pub name_sql: String,
    /// The elements of the column list, in order: the columns, then the table constraints.
    pub items: Vec<Item>,
    /// Everything after the column list, as written: the table options (`WITHOUT ROWID`,
    /// `STRICT`), or nothing.
    pub options: String,
    /// Between the name and the opening parenthesis (spaces, comments).
    before_list: String,
}

/// One element of the column list.
#[derive(Debug, Clone, PartialEq)]
pub enum Item {
    Column(ColumnDef),
    Constraint(TableConstraint),
}

/// A column definition.
#[derive(Debug, Clone, PartialEq)]
pub struct ColumnDef {
    /// The name, unquoted.
    pub name: String,
    /// The name as written (`a`, `"a b"`, `[a]`).
    pub name_sql: String,
    /// The declared type as written (`VARCHAR(10)`, `DOUBLE PRECISION`), or "" for none.
    pub type_sql: String,
    /// The column constraints, in order.
    pub constraints: Vec<ColumnConstraint>,
    layout: Layout,
    /// The text read and the parts it was read as: rendered as read while the parts are
    /// unchanged.
    source: Option<Box<Source>>,
}

/// A constraint of a column definition.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ColumnConstraint {
    pub kind: ConstraintKind,
    /// Its text as written, with its `CONSTRAINT name` and its `ON CONFLICT` clause.
    pub sql: String,
}

/// What a [`ColumnConstraint`] is.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ConstraintKind {
    PrimaryKey,
    NotNull,
    /// The `NULL` clause (allows NULL, SQLite's default).
    Null,
    Unique,
    Check,
    Default,
    Collate,
    /// `REFERENCES` (a foreign key), with its actions and `DEFERRABLE` clause.
    References,
    /// `GENERATED ALWAYS AS (…)` or `AS (…)`.
    Generated,
}

/// A table constraint element (`PRIMARY KEY (…)`, `UNIQUE (…)`, `CHECK (…)`,
/// `FOREIGN KEY (…) REFERENCES …`). SQLite allows several without a comma between them:
/// they are then one element.
#[derive(Debug, Clone, PartialEq)]
pub struct TableConstraint {
    /// Its text as written.
    pub sql: String,
    /// The columns it is declared on (`PRIMARY KEY`, `UNIQUE`, the local columns of a
    /// `FOREIGN KEY`), unquoted.
    pub columns: Vec<String>,
    /// Every name it uses that may be a column of the table: its columns, the identifiers
    /// of its `CHECK` expressions, the referenced columns of its foreign keys (a key may
    /// reference the table itself). Too many on purpose: a false mention refuses a change,
    /// a missed one would break the table.
    pub mentions: Vec<String>,
    layout: Layout,
}

/// The spaces and comments around an element of the column list.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
struct Layout {
    /// Before the element (after the end of the previous element's line).
    lead: String,
    /// Between the element and the comma or the closing parenthesis after it.
    trail: String,
    /// After the comma that follows the element, up to the end of that line: a comment
    /// there describes this element and goes with it.
    post: String,
}

#[derive(Debug, Clone, PartialEq)]
struct Source {
    text: String,
    name_sql: String,
    type_sql: String,
    constraints: Vec<ColumnConstraint>,
}

/// Reads the `CREATE TABLE` text of a table (`sqlite_schema.sql`). Refused (`Invalid`,
/// "cannot read this CREATE TABLE: …"): a virtual table, `CREATE TABLE … AS SELECT`, an
/// unterminated string, identifier or comment, an element or table option it cannot read,
/// anything after the statement.
pub fn parse(sql: &str) -> AppResult<CreateTable> {
    read_create_table(sql).map_err(|why| {
        AppError::new(
            ErrorKind::Invalid,
            format!("cannot read this CREATE TABLE: {why}"),
        )
    })
}

/// Whether `sql` (a view's or a trigger's text) uses `name` as an identifier: a bare word
/// or a quoted identifier equal to it, ignoring ASCII case as SQLite does; strings and
/// comments do not count. Text it cannot read counts as naming everything.
pub fn mentions_identifier(sql: &str, name: &str) -> bool {
    match lex(sql) {
        Ok(toks) => toks.iter().any(|t| {
            matches!(t.kind, Kind::Word | Kind::Quoted)
                && unquote(sql, *t).eq_ignore_ascii_case(name)
        }),
        Err(_) => true,
    }
}

impl CreateTable {
    /// The statement under the name `name_sql` (written as is, e.g. `"main"."t2"`): the
    /// text read, with only the edited elements written again.
    pub fn render(&self, name_sql: &str) -> String {
        let mut out = String::with_capacity(
            self.before_name.len()
                + name_sql.len()
                + self.items.len() * 48
                + self.options.len()
                + 8,
        );
        out.push_str(&self.before_name);
        if ends_in_word(&self.before_name) && starts_with_word(name_sql) {
            out.push(' ');
        }
        out.push_str(name_sql);
        out.push_str(&self.before_list);
        out.push('(');
        let last = self.items.len().saturating_sub(1);
        for (i, item) in self.items.iter().enumerate() {
            let layout = item.layout();
            out.push_str(&layout.lead);
            out.push_str(&item.text());
            out.push_str(&layout.trail);
            if i < last {
                out.push(',');
            }
            out.push_str(&layout.post);
        }
        out.push(')');
        out.push_str(&self.options);
        out
    }

    /// The column named `name` (ASCII case ignored, as SQLite does).
    pub fn column(&self, name: &str) -> Option<&ColumnDef> {
        self.items.iter().find_map(|item| match item {
            Item::Column(c) if c.name.eq_ignore_ascii_case(name) => Some(c),
            _ => None,
        })
    }

    /// The column named `name`, to edit.
    pub fn column_mut(&mut self, name: &str) -> Option<&mut ColumnDef> {
        self.items.iter_mut().find_map(|item| match item {
            Item::Column(c) if c.name.eq_ignore_ascii_case(name) => Some(c),
            _ => None,
        })
    }

    /// Whether something else in the definition names the column `name`: a table
    /// constraint, or another column's `CHECK`, generated expression or `REFERENCES`
    /// clause (the column's own constraints go with it).
    pub fn mentions(&self, name: &str) -> bool {
        self.items.iter().any(|item| match item {
            Item::Constraint(tc) => tc.mentions.iter().any(|m| m.eq_ignore_ascii_case(name)),
            Item::Column(c) => {
                !c.name.eq_ignore_ascii_case(name) && c.constraints.iter().any(|cc| cc.names(name))
            }
        })
    }

    /// Removes the column `name` with its line. Refused when the table has no such column,
    /// when it is the only column or the only column that is not generated (SQLite needs
    /// one), or when something else in the definition names it ([`CreateTable::mentions`]);
    /// nothing changes then.
    pub fn remove_column(&mut self, name: &str) -> AppResult<()> {
        let quoted = quote_ident(Dialect::Sqlite, name);
        let k = self
            .items
            .iter()
            .position(|item| matches!(item, Item::Column(c) if c.name.eq_ignore_ascii_case(name)))
            .ok_or_else(|| invalid(format!("the table has no column {quoted}")))?;
        let columns = self
            .items
            .iter()
            .filter(|item| matches!(item, Item::Column(_)))
            .count();
        if columns < 2 {
            return Err(invalid(format!(
                "column {quoted} is the only column of the table"
            )));
        }
        let plain = |item: &Item| {
            matches!(item, Item::Column(c)
                if !c.constraints.iter().any(|k| k.kind == ConstraintKind::Generated))
        };
        if plain(&self.items[k]) && self.items.iter().filter(|it| plain(it)).count() < 2 {
            return Err(invalid(format!(
                "column {quoted} is the only column of the table that is not generated"
            )));
        }
        if self.mentions(name) {
            return Err(invalid(format!(
                "column {quoted} is used by a table constraint or by another column's \
                 CHECK, generated expression or foreign key"
            )));
        }
        let removed = self.items.remove(k).layout().clone();
        if k == self.items.len() {
            // It closed the list: the element before it now does, keeping the end of its
            // own line and the closing parenthesis's line.
            if let Some(prev) = k.checked_sub(1).and_then(|p| self.items.get_mut(p)) {
                let prev = prev.layout_mut();
                let mut trail = std::mem::take(&mut prev.trail);
                trail.push_str(&std::mem::take(&mut prev.post));
                if let Some(end) = first_newline_end(&removed.trail) {
                    let from = if first_newline_end(&trail).is_some() {
                        end
                    } else {
                        end - 1
                    };
                    trail.push_str(&removed.trail[from..]);
                }
                prev.trail = trail;
            }
        } else if k == 0 {
            // The next element takes its place after the opening parenthesis.
            if let Some(next) = self.items.first_mut() {
                next.layout_mut().lead = removed.lead;
            }
        }
        Ok(())
    }

    /// Adds a column, written by the generator (`"c" INTEGER NOT NULL DEFAULT 0`), after
    /// the last column and before the table constraints, as SQLite's own `ADD COLUMN` does.
    /// Refused (nothing changes) when it is not one column definition this reader reads, or
    /// when the table already has a column of that name.
    pub fn push_column(&mut self, sql: String) -> AppResult<()> {
        let parts = read_new_column(&sql)
            .map_err(|why| invalid(format!("cannot read the new column: {why}")))?;
        if self.column(&parts.name).is_some() {
            return Err(invalid(format!(
                "the table already has a column {}",
                quote_ident(Dialect::Sqlite, &parts.name)
            )));
        }
        let gaps = || self.items.iter().map(Item::layout);
        let multiline = gaps().any(|l| {
            first_newline_end(&l.lead).is_some()
                || first_newline_end(&l.trail).is_some()
                || first_newline_end(&l.post).is_some()
        });
        let eol = if gaps()
            .any(|l| l.lead.contains("\r\n") || l.trail.contains("\r\n") || l.post.contains("\r\n"))
        {
            "\r\n"
        } else {
            "\n"
        };
        let k = self
            .items
            .iter()
            .position(|item| matches!(item, Item::Constraint(_)))
            .unwrap_or(self.items.len());
        let mut layout = Layout::default();
        if multiline {
            layout.lead = k
                .checked_sub(1)
                .and_then(|p| self.items.get(p))
                .map(|prev| indentation(&prev.layout().lead))
                .unwrap_or_default();
        } else {
            layout.lead = " ".into();
        }
        if k < self.items.len() {
            if multiline {
                layout.post = eol.into();
            }
        } else if let Some(prev) = k.checked_sub(1).and_then(|p| self.items.get_mut(p)) {
            // The new column closes the list: the end of the previous last element's line
            // stays with it, after its new comma; the closing parenthesis keeps its line.
            let prev = prev.layout_mut();
            match first_newline_end(&prev.trail) {
                Some(end) => {
                    let rest = prev.trail.split_off(end);
                    prev.post = std::mem::take(&mut prev.trail);
                    layout.trail = format!("{eol}{rest}");
                }
                None if multiline => prev.post = eol.into(),
                None => prev.post = String::new(),
            }
        }
        self.items
            .insert(k, Item::Column(ColumnDef::read(parts, layout)));
        Ok(())
    }
}

impl ColumnDef {
    fn read(parts: ColumnParts, layout: Layout) -> Self {
        let source = Source {
            text: parts.text,
            name_sql: parts.name_sql.clone(),
            type_sql: parts.type_sql.clone(),
            constraints: parts.constraints.clone(),
        };
        ColumnDef {
            name: parts.name,
            name_sql: parts.name_sql,
            type_sql: parts.type_sql,
            constraints: parts.constraints,
            layout,
            source: Some(Box::new(source)),
        }
    }

    /// Sets the declared type: one SQLite type name (`TEXT`, `VARCHAR(255)`,
    /// `DOUBLE PRECISION`), or "" for none. Refused (nothing changes) when the text is
    /// not one type name: a clause or a second column could otherwise slip in.
    pub fn set_type(&mut self, sql: &str) -> AppResult<()> {
        let sql = sql.trim();
        if !sql.is_empty() {
            read_type_fragment(sql).map_err(|why| invalid(format!("not a column type: {why}")))?;
        }
        self.type_sql = sql.to_string();
        Ok(())
    }

    /// Makes the column `NOT NULL` (`on`) or nullable: removes its `NULL` and `NOT NULL`
    /// clauses (with their names and `ON CONFLICT` clauses), then adds `NOT NULL` in place
    /// of the first one when `on`. A column whose only such clause is already one
    /// `NOT NULL` keeps it as written.
    pub fn set_not_null(&mut self, on: bool) {
        let nullity =
            |c: &ColumnConstraint| matches!(c.kind, ConstraintKind::Null | ConstraintKind::NotNull);
        let clauses: Vec<ConstraintKind> = self
            .constraints
            .iter()
            .filter(|c| nullity(c))
            .map(|c| c.kind)
            .collect();
        if on && clauses == [ConstraintKind::NotNull] {
            return;
        }
        let at = self.constraints.iter().position(nullity);
        self.constraints.retain(|c| !nullity(c));
        if on {
            let at = at
                .unwrap_or(self.constraints.len())
                .min(self.constraints.len());
            self.constraints.insert(
                at,
                ColumnConstraint {
                    kind: ConstraintKind::NotNull,
                    sql: "NOT NULL".into(),
                },
            );
        }
    }

    /// Sets the default (`None`: no default), in place of the first `DEFAULT` clause. The
    /// expression is written as is when SQLite takes it bare after `DEFAULT` (a literal, a
    /// signed number, a name such as `CURRENT_TIMESTAMP`, one parenthesized expression),
    /// else in parentheses (`datetime('now')` → `DEFAULT (datetime('now'))`). Refused
    /// (nothing changes) when it is not one expression.
    pub fn set_default(&mut self, expr: Option<&str>) -> AppResult<()> {
        let clause = match expr {
            Some(expr) => Some(
                default_clause(expr.trim())
                    .map_err(|why| invalid(format!("not a default value: {why}")))?,
            ),
            None => None,
        };
        let is_default = |c: &ColumnConstraint| c.kind == ConstraintKind::Default;
        let at = self.constraints.iter().position(is_default);
        self.constraints.retain(|c| !is_default(c));
        if let Some(sql) = clause {
            let at = at
                .unwrap_or(self.constraints.len())
                .min(self.constraints.len());
            self.constraints.insert(
                at,
                ColumnConstraint {
                    kind: ConstraintKind::Default,
                    sql,
                },
            );
        }
        Ok(())
    }

    /// The definition: as read while its parts are unchanged, else written from its parts.
    fn text(&self) -> Cow<'_, str> {
        if let Some(s) = &self.source
            && s.name_sql == self.name_sql
            && s.type_sql == self.type_sql
            && s.constraints == self.constraints
        {
            return Cow::Borrowed(&s.text);
        }
        let mut out = self.name_sql.clone();
        if !self.type_sql.is_empty() {
            out.push(' ');
            out.push_str(&self.type_sql);
        }
        for c in &self.constraints {
            out.push(' ');
            out.push_str(&c.sql);
        }
        Cow::Owned(out)
    }
}

impl ColumnConstraint {
    /// Whether this constraint uses `name` as a column: the identifiers of the expression
    /// of a `CHECK` or a generated column, the referenced columns of a `REFERENCES`.
    fn names(&self, name: &str) -> bool {
        match self.kind {
            ConstraintKind::Check | ConstraintKind::Generated | ConstraintKind::References => {
                match first_group_identifiers(&self.sql) {
                    Some(ids) => ids.iter().any(|id| id.eq_ignore_ascii_case(name)),
                    None => true,
                }
            }
            _ => false,
        }
    }
}

impl Item {
    fn layout(&self) -> &Layout {
        match self {
            Item::Column(c) => &c.layout,
            Item::Constraint(t) => &t.layout,
        }
    }

    fn layout_mut(&mut self) -> &mut Layout {
        match self {
            Item::Column(c) => &mut c.layout,
            Item::Constraint(t) => &mut t.layout,
        }
    }

    fn text(&self) -> Cow<'_, str> {
        match self {
            Item::Column(c) => c.text(),
            Item::Constraint(t) => Cow::Borrowed(&t.sql),
        }
    }
}

fn invalid(message: String) -> AppError {
    AppError::new(ErrorKind::Invalid, message)
}

// ---- Tokens ---------------------------------------------------------------------------

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Kind {
    Space,
    LineComment,
    BlockComment,
    /// A bare word: an identifier or a keyword.
    Word,
    /// `"x"`, `[x]` or `` `x` ``.
    Quoted,
    /// `'x'`.
    Str,
    /// `x'00'`.
    Blob,
    Number,
    LParen,
    RParen,
    Comma,
    Semicolon,
    Dot,
    /// Any other punctuation character.
    Op,
}

impl Kind {
    fn trivia(self) -> bool {
        matches!(self, Kind::Space | Kind::LineComment | Kind::BlockComment)
    }
}

/// A token: its kind and its byte range in the text (always on character boundaries: every
/// token starts and ends next to an ASCII byte or at an end of the text).
#[derive(Debug, Clone, Copy)]
struct Tok {
    kind: Kind,
    start: usize,
    end: usize,
}

/// SQLite's spaces (`sqlite3Isspace`).
fn is_space(b: u8) -> bool {
    matches!(b, b' ' | b'\t' | b'\n' | 0x0b | 0x0c | b'\r')
}

/// A character of a bare identifier (`IdChar`: every byte of a non-ASCII character is one).
fn is_word_byte(b: u8) -> bool {
    b.is_ascii_alphanumeric() || b == b'_' || b == b'$' || b >= 0x80
}

fn is_word_start(b: u8) -> bool {
    b.is_ascii_alphabetic() || b == b'_' || b >= 0x80
}

fn find(s: &[u8], from: usize, pat: &[u8]) -> Option<usize> {
    s.get(from..)?
        .windows(pat.len())
        .position(|w| w == pat)
        .map(|p| from + p)
}

/// The end of a quoted token opened at `open` by `quote` (doubled inside to escape it).
fn quote_end(s: &[u8], open: usize, quote: u8) -> Option<usize> {
    let mut i = open + 1;
    loop {
        let at = i + s.get(i..)?.iter().position(|&b| b == quote)?;
        if s.get(at + 1) == Some(&quote) {
            i = at + 2;
        } else {
            return Some(at + 1);
        }
    }
}

fn number_end(s: &[u8], mut i: usize) -> usize {
    while let Some(&b) = s.get(i) {
        if (b == b'e' || b == b'E')
            && matches!(s.get(i + 1), Some(b'+' | b'-'))
            && s.get(i + 2).is_some_and(u8::is_ascii_digit)
        {
            i += 2;
        } else if is_word_byte(b) || b == b'.' {
            i += 1;
        } else {
            break;
        }
    }
    i
}

/// The tokens of `src`, spaces and comments included, or why it cannot be split.
fn lex(src: &str) -> Result<Vec<Tok>, String> {
    let s = src.as_bytes();
    let mut toks = Vec::new();
    let mut i = 0;
    while let Some(&b) = s.get(i) {
        let start = i;
        let kind = if is_space(b) {
            while s.get(i).is_some_and(|&c| is_space(c)) {
                i += 1;
            }
            Kind::Space
        } else if b == b'-' && s.get(i + 1) == Some(&b'-') {
            i = find(s, i, b"\n").unwrap_or(s.len());
            Kind::LineComment
        } else if b == b'/' && s.get(i + 1) == Some(&b'*') {
            i = find(s, i + 2, b"*/").ok_or("a comment is not closed")? + 2;
            Kind::BlockComment
        } else if (b == b'x' || b == b'X') && s.get(i + 1) == Some(&b'\'') {
            i = quote_end(s, i + 1, b'\'').ok_or("a blob literal is not closed")?;
            Kind::Blob
        } else if is_word_start(b) {
            while s.get(i).is_some_and(|&c| is_word_byte(c)) {
                i += 1;
            }
            Kind::Word
        } else if b.is_ascii_digit() || (b == b'.' && s.get(i + 1).is_some_and(u8::is_ascii_digit))
        {
            i = number_end(s, i);
            Kind::Number
        } else {
            i += 1;
            match b {
                b'\'' => {
                    i = quote_end(s, start, b'\'').ok_or("a string is not closed")?;
                    Kind::Str
                }
                b'"' | b'`' => {
                    i = quote_end(s, start, b).ok_or("a quoted name is not closed")?;
                    Kind::Quoted
                }
                b'[' => {
                    i = find(s, start, b"]").ok_or("a [name] is not closed")? + 1;
                    Kind::Quoted
                }
                b'(' => Kind::LParen,
                b')' => Kind::RParen,
                b',' => Kind::Comma,
                b';' => Kind::Semicolon,
                b'.' => Kind::Dot,
                0 => return Err("the text holds a NUL character".into()),
                c if c.is_ascii_control() => {
                    return Err(format!("the text holds the control character {c:#04x}"));
                }
                _ => Kind::Op,
            }
        };
        toks.push(Tok {
            kind,
            start,
            end: i,
        });
    }
    Ok(toks)
}

/// The name a name token stands for: quotes removed, doubled quotes undoubled.
fn unquote(src: &str, t: Tok) -> String {
    let text = &src[t.start..t.end];
    let inner = || &text[1..text.len() - 1];
    match t.kind {
        Kind::Quoted if text.starts_with('[') => inner().to_string(),
        Kind::Quoted if text.starts_with('`') => inner().replace("``", "`"),
        Kind::Quoted => inner().replace("\"\"", "\""),
        Kind::Str => inner().replace("''", "'"),
        _ => text.to_string(),
    }
}

/// The identifiers inside the first parenthesized group of `sql` (none without a group);
/// `None` when it cannot be read.
fn first_group_identifiers(sql: &str) -> Option<Vec<String>> {
    let toks = lex(sql).ok()?;
    let mut sig = toks.into_iter().filter(|t| !t.kind.trivia());
    if !sig.by_ref().any(|t| t.kind == Kind::LParen) {
        return Some(Vec::new());
    }
    let mut depth = 1usize;
    let mut ids = Vec::new();
    for t in sig {
        match t.kind {
            Kind::LParen => depth += 1,
            Kind::RParen => {
                depth -= 1;
                if depth == 0 {
                    return Some(ids);
                }
            }
            Kind::Word | Kind::Quoted => ids.push(unquote(sql, t)),
            _ => {}
        }
    }
    None
}

// ---- Spaces and comments between elements -------------------------------------------

/// The end of the first line break of `trivia` (spaces and comments) that is not inside a
/// block comment, i.e. the index just after that `\n`.
fn first_newline_end(trivia: &str) -> Option<usize> {
    let b = trivia.as_bytes();
    let mut i = 0;
    while let Some(&c) = b.get(i) {
        if c == b'\n' {
            return Some(i + 1);
        }
        if c == b'/' && b.get(i + 1) == Some(&b'*') {
            i = find(b, i + 2, b"*/")? + 2;
        } else if c == b'-' && b.get(i + 1) == Some(&b'-') {
            i = find(b, i, b"\n")?;
        } else {
            i += 1;
        }
    }
    None
}

/// The indentation of an element: the spaces of the last line of its leading trivia.
fn indentation(lead: &str) -> String {
    let mut rest = lead;
    while let Some(end) = first_newline_end(rest) {
        rest = &rest[end..];
    }
    if rest.bytes().all(|b| b == b' ' || b == b'\t') {
        rest.to_string()
    } else {
        String::new()
    }
}

fn ends_in_word(s: &str) -> bool {
    s.as_bytes().last().is_some_and(|&b| is_word_byte(b))
}

fn starts_with_word(s: &str) -> bool {
    s.as_bytes().first().is_some_and(|&b| is_word_byte(b))
}

// ---- Reading --------------------------------------------------------------------------

/// A cursor over the significant tokens of one part of the text.
struct Cursor<'a> {
    src: &'a str,
    toks: &'a [Tok],
    i: usize,
}

impl<'a> Cursor<'a> {
    fn new(src: &'a str, toks: &'a [Tok]) -> Self {
        Cursor { src, toks, i: 0 }
    }

    fn at_end(&self) -> bool {
        self.i >= self.toks.len()
    }

    fn tok(&self, ahead: usize) -> Option<Tok> {
        self.toks.get(self.i + ahead).copied()
    }

    fn kind(&self) -> Option<Kind> {
        self.tok(0).map(|t| t.kind)
    }

    fn kw_at(&self, ahead: usize, kw: &str) -> bool {
        self.tok(ahead).is_some_and(|t| {
            t.kind == Kind::Word && self.src[t.start..t.end].eq_ignore_ascii_case(kw)
        })
    }

    fn is_kw(&self, kw: &str) -> bool {
        self.kw_at(0, kw)
    }

    fn eat_kw(&mut self, kw: &str) -> bool {
        let found = self.is_kw(kw);
        if found {
            self.i += 1;
        }
        found
    }

    fn eat_any_kw(&mut self, kws: &[&str]) -> bool {
        kws.iter().any(|kw| self.eat_kw(kw))
    }

    fn expect_any_kw(&mut self, kws: &[&str], after: &str) -> Result<(), String> {
        if self.eat_any_kw(kws) {
            Ok(())
        } else {
            Err(format!(
                "expected {} after {after}, found {}",
                kws.join(" or "),
                self.describe()
            ))
        }
    }

    /// A name: a bare word, a quoted identifier or a string (SQLite's `nm`).
    fn eat_name(&mut self) -> Option<Tok> {
        let t = self
            .tok(0)
            .filter(|t| matches!(t.kind, Kind::Word | Kind::Quoted | Kind::Str))?;
        self.i += 1;
        Some(t)
    }

    fn expect_name(&mut self, after: &str) -> Result<Tok, String> {
        self.eat_name()
            .ok_or_else(|| format!("expected a name after {after}, found {}", self.describe()))
    }

    /// Skips a parenthesized group starting at the cursor.
    fn skip_group(&mut self, after: &str) -> Result<(), String> {
        if self.kind() != Some(Kind::LParen) {
            return Err(format!(
                "expected ( after {after}, found {}",
                self.describe()
            ));
        }
        let mut depth = 0usize;
        while let Some(t) = self.tok(0) {
            self.i += 1;
            match t.kind {
                Kind::LParen => depth += 1,
                Kind::RParen => {
                    depth = depth.saturating_sub(1);
                    if depth == 0 {
                        return Ok(());
                    }
                }
                _ => {}
            }
        }
        Err("a parenthesis is not closed".into())
    }

    /// The text from token `from` to the last token read.
    fn span(&self, from: usize) -> &'a str {
        match (
            self.toks.get(from),
            self.i.checked_sub(1).and_then(|l| self.toks.get(l)),
        ) {
            (Some(a), Some(b)) if a.start <= b.end => &self.src[a.start..b.end],
            _ => "",
        }
    }

    fn describe(&self) -> String {
        match self.tok(0) {
            Some(t) => {
                let text = &self.src[t.start..t.end];
                let short: String = text.chars().take(24).collect();
                if short.len() < text.len() {
                    format!("`{short}…`")
                } else {
                    format!("`{short}`")
                }
            }
            None => "the end".into(),
        }
    }
}

const TABLE_CONSTRAINT_STARTS: &[&str] = &["CONSTRAINT", "PRIMARY", "UNIQUE", "CHECK", "FOREIGN"];

/// The words that start a column constraint, and so end a column's type.
const COLUMN_CONSTRAINT_STARTS: &[&str] = &[
    "CONSTRAINT",
    "PRIMARY",
    "NOT",
    "NULL",
    "UNIQUE",
    "CHECK",
    "DEFAULT",
    "COLLATE",
    "REFERENCES",
    "GENERATED",
    "AS",
    "DEFERRABLE",
];

fn read_create_table(src: &str) -> Result<CreateTable, String> {
    let all = lex(src)?;
    if all.last().is_some_and(|t| t.kind == Kind::LineComment) {
        return Err("the text ends inside a -- comment".into());
    }
    let toks: Vec<Tok> = all.into_iter().filter(|t| !t.kind.trivia()).collect();
    let mut c = Cursor::new(src, &toks);
    if !c.eat_kw("CREATE") {
        return Err("it is not a CREATE TABLE statement".into());
    }
    c.eat_any_kw(&["TEMP", "TEMPORARY"]);
    if c.is_kw("VIRTUAL") {
        return Err("it is a virtual table".into());
    }
    if !c.eat_kw("TABLE") {
        return Err("it is not a CREATE TABLE statement".into());
    }
    if c.is_kw("IF") && c.kw_at(1, "NOT") && c.kw_at(2, "EXISTS") {
        c.i += 3;
    }
    let first = c.i;
    c.expect_name("CREATE TABLE")?;
    if c.kind() == Some(Kind::Dot) {
        c.i += 1;
        c.expect_name("the schema name")?;
    }
    let name_sql = c.span(first);
    let name_end = toks[c.i - 1].end;
    match c.kind() {
        Some(Kind::LParen) => {}
        _ if c.is_kw("AS") => return Err("CREATE TABLE … AS SELECT has no column list".into()),
        _ => return Err(format!("expected the column list, found {}", c.describe())),
    }
    let open = c.i;
    c.skip_group("the table name")?;
    let close = c.i - 1;

    // The elements: cut at the commas outside parentheses.
    let body = &toks[open + 1..close];
    let mut ranges = Vec::new();
    let mut depth = 0usize;
    let mut from = 0;
    for (j, t) in body.iter().enumerate() {
        match t.kind {
            Kind::LParen => depth += 1,
            Kind::RParen => depth = depth.saturating_sub(1),
            Kind::Comma if depth == 0 => {
                ranges.push((from, j));
                from = j + 1;
            }
            _ => {}
        }
    }
    ranges.push((from, body.len()));

    let mut items: Vec<Item> = Vec::with_capacity(ranges.len());
    let last = ranges.len() - 1;
    for (k, &(a, b)) in ranges.iter().enumerate() {
        if a == b {
            return Err("an element of the column list is empty".into());
        }
        let seg_start = if k == 0 {
            toks[open].end
        } else {
            body[a - 1].end
        };
        let seg_end = if k == last {
            toks[close].start
        } else {
            body[b].start
        };
        let (text_start, text_end) = (body[a].start, body[b - 1].end);
        let mut lead = &src[seg_start..text_start];
        if let Some(prev) = items.last_mut() {
            // The end of the previous element's line, after its comma, is its own.
            let end = first_newline_end(lead).unwrap_or(0);
            prev.layout_mut().post = lead[..end].to_string();
            lead = &lead[end..];
        }
        let layout = Layout {
            lead: lead.to_string(),
            trail: src[text_end..seg_end].to_string(),
            post: String::new(),
        };
        let mut e = Cursor::new(src, &body[a..b]);
        let item = if TABLE_CONSTRAINT_STARTS.iter().any(|kw| e.is_kw(kw)) {
            let (columns, mentions) = read_table_constraint(&mut e)?;
            Item::Constraint(TableConstraint {
                sql: src[text_start..text_end].to_string(),
                columns,
                mentions,
                layout,
            })
        } else {
            if items.iter().any(|it| matches!(it, Item::Constraint(_))) {
                return Err("a column comes after the table constraints".into());
            }
            Item::Column(ColumnDef::read(read_column(&mut e)?, layout))
        };
        items.push(item);
    }
    if !items.iter().any(|it| matches!(it, Item::Column(_))) {
        return Err("the table has no column".into());
    }

    c.i = close + 1;
    read_options(&mut c)?;

    Ok(CreateTable {
        before_name: src[..toks[first].start].to_string(),
        name_sql: name_sql.to_string(),
        items,
        options: src[toks[close].end..].to_string(),
        before_list: src[name_end..toks[open].start].to_string(),
    })
}

/// `WITHOUT ROWID` and `STRICT`, separated by commas, then the end of the text.
fn read_options(c: &mut Cursor) -> Result<(), String> {
    if c.at_end() {
        return Ok(());
    }
    loop {
        if c.eat_kw("WITHOUT") {
            c.expect_any_kw(&["ROWID"], "WITHOUT")?;
        } else if !c.eat_kw("STRICT") {
            return Err(format!("unexpected {} after the column list", c.describe()));
        }
        if c.at_end() {
            return Ok(());
        }
        if c.kind() != Some(Kind::Comma) {
            return Err(format!("unexpected {} after a table option", c.describe()));
        }
        c.i += 1;
    }
}

/// A column definition, as read.
struct ColumnParts {
    name: String,
    name_sql: String,
    type_sql: String,
    constraints: Vec<ColumnConstraint>,
    text: String,
}

/// Reads a whole column definition: the name, the type, the constraints, to the end of
/// the cursor's tokens.
fn read_column(c: &mut Cursor) -> Result<ColumnParts, String> {
    let name_tok = c
        .eat_name()
        .ok_or_else(|| format!("expected a column name, found {}", c.describe()))?;
    let name = unquote(c.src, name_tok);
    let name_sql = c.span(0).to_string();
    let type_from = c.i;
    read_type(c)?;
    let type_sql = if c.i > type_from {
        c.span(type_from).to_string()
    } else {
        String::new()
    };
    if strips_always(&type_sql) {
        return Err(format!(
            "column {}: a type ending in ALWAYS",
            quote_ident(Dialect::Sqlite, &name)
        ));
    }
    // After a type without a size, SQLite reads GENERATED ALWAYS as more type words and
    // then drops them from the type by its text, trimming spaces only: a comment before
    // GENERATED would stay in the declared type (and may change its affinity).
    if let (Some(last), Some(next)) = (c.i.checked_sub(1).and_then(|l| c.toks.get(l)), c.tok(0))
        && c.i > type_from
        && last.kind != Kind::RParen
        && c.is_kw("GENERATED")
        && !c.src.as_bytes()[last.end..next.start]
            .iter()
            .all(|&b| is_space(b))
    {
        return Err(format!(
            "column {}: a comment between the type and GENERATED ALWAYS",
            quote_ident(Dialect::Sqlite, &name)
        ));
    }
    let mut constraints = Vec::new();
    while !c.at_end() {
        constraints.push(read_column_constraint(c, &name)?);
    }
    Ok(ColumnParts {
        name,
        name_sql,
        type_sql,
        constraints,
        text: c.span(0).to_string(),
    })
}

/// A type: names (`DOUBLE PRECISION`) and an optional parenthesized size, as SQLite's
/// `typetoken` reads it. Reads nothing when the next word starts a constraint.
fn read_type(c: &mut Cursor) -> Result<(), String> {
    let from = c.i;
    while let Some(t) = c.tok(0) {
        let word = match t.kind {
            Kind::Word => !COLUMN_CONSTRAINT_STARTS.iter().any(|kw| c.is_kw(kw)),
            Kind::Quoted | Kind::Str => true,
            _ => false,
        };
        if !word {
            break;
        }
        c.i += 1;
    }
    if c.i > from && c.kind() == Some(Kind::LParen) {
        c.skip_group("the type")?;
    }
    Ok(())
}

/// Whether SQLite would cut the end of this declared type: it drops a trailing `ALWAYS`
/// (then `GENERATED`) from a type of 16 bytes or more, meant for `GENERATED ALWAYS` read as
/// type words; whether the words before a `GENERATED ALWAYS AS` clause are cut would then
/// depend on what follows the type, which an edit may change.
fn strips_always(type_sql: &str) -> bool {
    let b = type_sql.as_bytes();
    b.len() >= 16 && b[b.len() - 6..].eq_ignore_ascii_case(b"always")
}

/// `ON CONFLICT <resolution>`, when there.
fn read_on_conflict(c: &mut Cursor) -> Result<(), String> {
    if c.eat_kw("ON") {
        c.expect_any_kw(&["CONFLICT"], "ON")?;
        c.expect_any_kw(
            &["ROLLBACK", "ABORT", "FAIL", "IGNORE", "REPLACE"],
            "ON CONFLICT",
        )?;
    }
    Ok(())
}

fn read_column_constraint(c: &mut Cursor, column: &str) -> Result<ColumnConstraint, String> {
    let from = c.i;
    let column = quote_ident(Dialect::Sqlite, column);
    if c.eat_kw("CONSTRAINT") {
        c.expect_name("CONSTRAINT")?;
        if c.at_end() {
            return Err(format!(
                "column {column}: a CONSTRAINT name without its constraint"
            ));
        }
    }
    let kind = if c.eat_kw("PRIMARY") {
        c.expect_any_kw(&["KEY"], "PRIMARY")?;
        c.eat_any_kw(&["ASC", "DESC"]);
        read_on_conflict(c)?;
        c.eat_kw("AUTOINCREMENT");
        ConstraintKind::PrimaryKey
    } else if c.is_kw("NOT") && c.kw_at(1, "NULL") {
        c.i += 2;
        read_on_conflict(c)?;
        ConstraintKind::NotNull
    } else if c.eat_kw("NULL") {
        read_on_conflict(c)?;
        ConstraintKind::Null
    } else if c.eat_kw("UNIQUE") {
        read_on_conflict(c)?;
        ConstraintKind::Unique
    } else if c.eat_kw("CHECK") {
        c.skip_group("CHECK")?;
        ConstraintKind::Check
    } else if c.eat_kw("DEFAULT") {
        read_default_value(c)?;
        ConstraintKind::Default
    } else if c.eat_kw("COLLATE") {
        c.expect_name("COLLATE")?;
        ConstraintKind::Collate
    } else if c.eat_kw("REFERENCES") {
        read_references(c)?;
        ConstraintKind::References
    } else if c.is_kw("GENERATED") {
        // SQLite may read GENERATED ALWAYS as part of the type and drops it from there by
        // its text: anything but spaces between the two words would make that differ.
        let (g, a) = (c.tok(0), c.tok(1));
        c.i += 1;
        c.expect_any_kw(&["ALWAYS"], "GENERATED")?;
        if let (Some(g), Some(a)) = (g, a)
            && !c.src.as_bytes()[g.end..a.start]
                .iter()
                .all(|&b| is_space(b))
        {
            return Err(format!(
                "column {column}: a comment inside GENERATED ALWAYS"
            ));
        }
        c.expect_any_kw(&["AS"], "GENERATED ALWAYS")?;
        read_generated(c)?;
        ConstraintKind::Generated
    } else if c.eat_kw("AS") {
        read_generated(c)?;
        ConstraintKind::Generated
    } else if c.is_kw("DEFERRABLE") || (c.is_kw("NOT") && c.kw_at(1, "DEFERRABLE")) {
        // SQLite applies it to the table's last foreign key, wherever that is.
        return Err(format!(
            "column {column}: a DEFERRABLE clause outside a REFERENCES clause"
        ));
    } else {
        return Err(format!("unexpected {} in column {column}", c.describe()));
    };
    Ok(ColumnConstraint {
        kind,
        sql: c.span(from).to_string(),
    })
}

/// The value after `DEFAULT`: a parenthesized expression, a literal, a signed literal or
/// a name (SQLite's `DEFAULT term`, `DEFAULT (expr)`, `DEFAULT ±term`, `DEFAULT id`).
fn read_default_value(c: &mut Cursor) -> Result<(), String> {
    let term = |c: &Cursor, signed: bool| match c.tok(0) {
        Some(t) => match t.kind {
            Kind::Number | Kind::Str | Kind::Blob => true,
            Kind::Quoted => !signed,
            Kind::Word => c.is_kw("NULL") || !COLUMN_CONSTRAINT_STARTS.iter().any(|kw| c.is_kw(kw)),
            _ => false,
        },
        None => false,
    };
    match c.tok(0) {
        Some(t) if t.kind == Kind::LParen => c.skip_group("DEFAULT"),
        Some(t) if t.kind == Kind::Op && matches!(&c.src[t.start..t.end], "+" | "-") => {
            c.i += 1;
            if !term(c, true) {
                return Err(format!("unexpected {} in a DEFAULT value", c.describe()));
            }
            c.i += 1;
            Ok(())
        }
        _ if term(c, false) => {
            c.i += 1;
            Ok(())
        }
        _ => Err(format!("unexpected {} after DEFAULT", c.describe())),
    }
}

/// `AS (expr)` then `STORED` or `VIRTUAL` when there (the `AS` is read).
fn read_generated(c: &mut Cursor) -> Result<(), String> {
    c.skip_group("AS")?;
    c.eat_any_kw(&["STORED", "VIRTUAL"]);
    Ok(())
}

/// A list of column names in parentheses (`PRIMARY KEY`, `UNIQUE`, `FOREIGN KEY`,
/// `REFERENCES`), each with its `COLLATE` and sort order.
fn read_name_list(c: &mut Cursor, after: &str, primary_key: bool) -> Result<Vec<String>, String> {
    if c.kind() != Some(Kind::LParen) {
        return Err(format!("expected ( after {after}, found {}", c.describe()));
    }
    c.i += 1;
    let mut names = Vec::new();
    loop {
        let t = c.eat_name().ok_or_else(|| {
            format!(
                "expected a column name in the list after {after}, found {}",
                c.describe()
            )
        })?;
        names.push(unquote(c.src, t));
        if c.eat_kw("COLLATE") {
            c.expect_name("COLLATE")?;
        }
        c.eat_any_kw(&["ASC", "DESC"]);
        if primary_key {
            c.eat_kw("AUTOINCREMENT");
        }
        match c.kind() {
            Some(Kind::Comma) => c.i += 1,
            Some(Kind::RParen) => {
                c.i += 1;
                return Ok(names);
            }
            _ => {
                return Err(format!(
                    "unexpected {} in the list after {after}",
                    c.describe()
                ));
            }
        }
    }
}

/// What follows `REFERENCES`: the table, its columns, the actions, the `DEFERRABLE`
/// clause. Returns the referenced columns.
fn read_references(c: &mut Cursor) -> Result<Vec<String>, String> {
    c.expect_name("REFERENCES")?;
    let columns = if c.kind() == Some(Kind::LParen) {
        read_name_list(c, "REFERENCES", false)?
    } else {
        Vec::new()
    };
    loop {
        if c.eat_kw("MATCH") {
            c.expect_name("MATCH")?;
        } else if c.eat_kw("ON") {
            c.expect_any_kw(&["DELETE", "UPDATE", "INSERT"], "ON")?;
            if c.eat_kw("SET") {
                c.expect_any_kw(&["NULL", "DEFAULT"], "SET")?;
            } else if c.eat_kw("NO") {
                c.expect_any_kw(&["ACTION"], "NO")?;
            } else {
                c.expect_any_kw(&["CASCADE", "RESTRICT", "SET", "NO"], "ON DELETE / UPDATE")?;
            }
        } else {
            break;
        }
    }
    if c.is_kw("NOT") && c.kw_at(1, "DEFERRABLE") {
        c.i += 2;
        read_initially(c)?;
    } else if c.eat_kw("DEFERRABLE") {
        read_initially(c)?;
    }
    Ok(columns)
}

fn read_initially(c: &mut Cursor) -> Result<(), String> {
    if c.eat_kw("INITIALLY") {
        c.expect_any_kw(&["DEFERRED", "IMMEDIATE"], "INITIALLY")?;
    }
    Ok(())
}

/// One table constraint element (possibly several constraints without commas between
/// them): its columns and its mentions.
fn read_table_constraint(c: &mut Cursor) -> Result<(Vec<String>, Vec<String>), String> {
    let mut columns = Vec::new();
    let mut mentions = Vec::new();
    while !c.at_end() {
        if c.eat_kw("CONSTRAINT") {
            c.expect_name("CONSTRAINT")?;
            if c.at_end() {
                return Err("a CONSTRAINT name without its constraint".into());
            }
        }
        if c.eat_kw("PRIMARY") {
            c.expect_any_kw(&["KEY"], "PRIMARY")?;
            columns.extend(read_name_list(c, "PRIMARY KEY", true)?);
            read_on_conflict(c)?;
        } else if c.eat_kw("UNIQUE") {
            columns.extend(read_name_list(c, "UNIQUE", false)?);
            read_on_conflict(c)?;
        } else if c.eat_kw("CHECK") {
            let from = c.i;
            c.skip_group("CHECK")?;
            for &t in &c.toks[from..c.i] {
                if matches!(t.kind, Kind::Word | Kind::Quoted) {
                    mentions.push(unquote(c.src, t));
                }
            }
            read_on_conflict(c)?;
        } else if c.eat_kw("FOREIGN") {
            c.expect_any_kw(&["KEY"], "FOREIGN")?;
            columns.extend(read_name_list(c, "FOREIGN KEY", false)?);
            c.expect_any_kw(&["REFERENCES"], "FOREIGN KEY (…)")?;
            mentions.extend(read_references(c)?);
        } else {
            return Err(format!("unexpected {} in a table constraint", c.describe()));
        }
    }
    mentions.extend(columns.iter().cloned());
    Ok((columns, mentions))
}

/// The significant tokens of a fragment the generator writes into a definition (a type, a
/// default, a new column): no comment, no `;`, parentheses closed.
fn fragment_tokens(sql: &str) -> Result<Vec<Tok>, String> {
    let toks = lex(sql)?;
    if toks
        .iter()
        .any(|t| matches!(t.kind, Kind::LineComment | Kind::BlockComment))
    {
        return Err("it holds a comment".into());
    }
    let sig: Vec<Tok> = toks.into_iter().filter(|t| !t.kind.trivia()).collect();
    if sig.is_empty() {
        return Err("it is empty".into());
    }
    let mut depth = 0usize;
    for t in &sig {
        match t.kind {
            Kind::Semicolon => return Err("it holds a ;".into()),
            Kind::LParen => depth += 1,
            Kind::RParen => {
                depth = depth
                    .checked_sub(1)
                    .ok_or("it closes a parenthesis it did not open")?;
            }
            _ => {}
        }
    }
    if depth != 0 {
        return Err("a parenthesis is not closed".into());
    }
    Ok(sig)
}

fn read_new_column(sql: &str) -> Result<ColumnParts, String> {
    let toks = fragment_tokens(sql)?;
    let mut c = Cursor::new(sql, &toks);
    if TABLE_CONSTRAINT_STARTS.iter().any(|kw| c.is_kw(kw)) {
        return Err("it is a table constraint".into());
    }
    read_column(&mut c)
}

fn read_type_fragment(sql: &str) -> Result<(), String> {
    if strips_always(sql) {
        return Err("it ends in ALWAYS".into());
    }
    let toks = fragment_tokens(sql)?;
    let mut c = Cursor::new(sql, &toks);
    read_type(&mut c)?;
    if c.i == 0 || !c.at_end() {
        return Err(format!("unexpected {}", c.describe()));
    }
    Ok(())
}

/// `DEFAULT <expr>` when SQLite takes `expr` bare, else `DEFAULT (<expr>)`.
fn default_clause(expr: &str) -> Result<String, String> {
    let toks = fragment_tokens(expr)?;
    let mut depth = 0usize;
    for t in &toks {
        match t.kind {
            Kind::LParen => depth += 1,
            Kind::RParen => depth = depth.saturating_sub(1),
            Kind::Comma if depth == 0 => return Err("it holds a , outside parentheses".into()),
            _ => {}
        }
    }
    let mut c = Cursor::new(expr, &toks);
    if read_default_value(&mut c).is_ok() && c.at_end() {
        Ok(format!("DEFAULT {expr}"))
    } else {
        Ok(format!("DEFAULT ({expr})"))
    }
}

#[cfg(test)]
mod tests {
    use rusqlite::Connection;
    use rusqlite::types::ValueRef;

    use super::*;
    use ConstraintKind::*;

    const REFUSED: &str = "cannot read this CREATE TABLE: ";

    fn read(sql: &str) -> CreateTable {
        parse(sql).unwrap_or_else(|e| panic!("{sql:?} should read: {}", e.message))
    }

    fn columns(ct: &CreateTable) -> Vec<&ColumnDef> {
        ct.items
            .iter()
            .filter_map(|it| match it {
                Item::Column(c) => Some(c),
                Item::Constraint(_) => None,
            })
            .collect()
    }

    fn table_constraints(ct: &CreateTable) -> Vec<&TableConstraint> {
        ct.items
            .iter()
            .filter_map(|it| match it {
                Item::Constraint(t) => Some(t),
                Item::Column(_) => None,
            })
            .collect()
    }

    fn names(ct: &CreateTable) -> Vec<String> {
        columns(ct).iter().map(|c| c.name.clone()).collect()
    }

    fn kinds(c: &ColumnDef) -> Vec<ConstraintKind> {
        c.constraints.iter().map(|k| k.kind).collect()
    }

    fn column_text(ct: &CreateTable, name: &str) -> String {
        ct.column(name)
            .unwrap_or_else(|| panic!("no column {name}"))
            .text()
            .to_string()
    }

    fn assert_round_trip(sql: &str) -> CreateTable {
        let ct = read(sql);
        assert_eq!(ct.render(&ct.name_sql), sql, "round trip");
        ct
    }

    // ---- SQLite as the oracle -------------------------------------------------------

    /// One column as SQLite reads it (`PRAGMA table_xinfo`).
    #[derive(Debug, Clone, PartialEq)]
    struct ColInfo {
        name: String,
        ty: String,
        notnull: i64,
        dflt: Option<String>,
        pk: i64,
        hidden: i64,
    }

    /// What SQLite makes of a `CREATE TABLE` text.
    #[derive(Debug, Clone)]
    struct Shape {
        columns: Vec<ColInfo>,
        /// `PRAGMA index_list` + `index_xinfo`, one line per index, sorted.
        indexes: Vec<String>,
        /// `PRAGMA foreign_key_list`: (from column, the rest of the row).
        foreign_keys: Vec<(String, String)>,
        without_rowid: bool,
        strict: bool,
        /// The text SQLite stores in `sqlite_schema.sql`.
        stored: String,
    }

    /// Runs `create` in a fresh in-memory database, then `then` with the table's qualified
    /// name, and reads the table back; `None` when SQLite refuses either.
    fn sqlite_reads_after(create: &str, then: impl Fn(&str) -> String) -> Option<Shape> {
        let conn = Connection::open_in_memory().unwrap();
        conn.execute(create, []).ok()?;
        let find = |conn: &Connection| -> Option<(String, String)> {
            conn.query_row(
                "SELECT 'main', name FROM main.sqlite_master \
                 WHERE type = 'table' AND name NOT LIKE 'sqlite\\_%' ESCAPE '\\' \
                 UNION ALL SELECT 'temp', name FROM temp.sqlite_master \
                 WHERE type = 'table' AND name NOT LIKE 'sqlite\\_%' ESCAPE '\\'",
                [],
                |r| Ok((r.get(0)?, r.get(1)?)),
            )
            .ok()
        };
        let (schema, table) = find(&conn)?;
        let qualified = format!(
            "\"{}\".\"{}\"",
            schema.replace('"', "\"\""),
            table.replace('"', "\"\"")
        );
        let more = then(&qualified);
        if !more.is_empty() {
            conn.execute(&more, []).ok()?;
        }
        let (schema, table) = find(&conn)?;
        let stored: String = conn
            .query_row(
                &format!("SELECT sql FROM \"{schema}\".sqlite_master WHERE name = ?1"),
                [&table],
                |r| r.get(0),
            )
            .unwrap();
        let mut stmt = conn
            .prepare(
                "SELECT name, type, \"notnull\", dflt_value, pk, hidden \
                 FROM pragma_table_xinfo(?1, ?2) ORDER BY cid",
            )
            .unwrap();
        let columns = stmt
            .query_map([&table, &schema], |r| {
                Ok(ColInfo {
                    name: r.get(0)?,
                    ty: match r.get_ref(1)? {
                        ValueRef::Text(b) | ValueRef::Blob(b) => {
                            String::from_utf8_lossy(b).into_owned()
                        }
                        _ => String::new(),
                    },
                    notnull: r.get(2)?,
                    dflt: r.get(3)?,
                    pk: r.get(4)?,
                    hidden: r.get(5)?,
                })
            })
            .unwrap()
            .collect::<Result<Vec<_>, _>>()
            .unwrap();
        let mut stmt = conn
            .prepare(
                "SELECT l.\"unique\", l.origin, l.partial, \
                 (SELECT group_concat(coalesce(i.name, '<expr>') || ' ' || i.desc || ' ' \
                  || i.coll, ', ') FROM pragma_index_xinfo(l.name, ?2) i WHERE i.key) \
                 FROM pragma_index_list(?1, ?2) l ORDER BY l.name",
            )
            .unwrap();
        // Without their names: SQLite numbers its automatic indexes in the order it
        // creates them, which a primary key's type decides.
        let mut indexes = stmt
            .query_map([&table, &schema], |r| {
                Ok(format!(
                    "{} {} {} {}",
                    r.get::<_, i64>(0)?,
                    r.get::<_, String>(1)?,
                    r.get::<_, i64>(2)?,
                    r.get::<_, Option<String>>(3)?.unwrap_or_default()
                ))
            })
            .unwrap()
            .collect::<Result<Vec<_>, _>>()
            .unwrap();
        indexes.sort();
        let mut stmt = conn
            .prepare(
                "SELECT \"from\", \"table\", \"to\", on_update, on_delete, \"match\", seq \
                 FROM pragma_foreign_key_list(?1, ?2) ORDER BY id, seq",
            )
            .unwrap();
        let foreign_keys = stmt
            .query_map([&table, &schema], |r| {
                Ok((
                    r.get::<_, String>(0)?,
                    format!(
                        "{} {:?} {} {} {} {}",
                        r.get::<_, String>(1)?,
                        r.get::<_, Option<String>>(2)?,
                        r.get::<_, String>(3)?,
                        r.get::<_, String>(4)?,
                        r.get::<_, String>(5)?,
                        r.get::<_, i64>(6)?
                    ),
                ))
            })
            .unwrap()
            .collect::<Result<Vec<_>, _>>()
            .unwrap();
        let (without_rowid, strict): (bool, bool) = conn
            .query_row(
                "SELECT wr, strict FROM pragma_table_list WHERE schema = ?1 AND name = ?2",
                [&schema, &table],
                |r| Ok((r.get(0)?, r.get(1)?)),
            )
            .unwrap();
        Some(Shape {
            columns,
            indexes,
            foreign_keys,
            without_rowid,
            strict,
            stored,
        })
    }

    fn sqlite_reads(create: &str) -> Option<Shape> {
        sqlite_reads_after(create, |_| String::new())
    }

    fn is_sqlite_space(c: char) -> bool {
        matches!(c, ' ' | '\t' | '\n' | '\u{b}' | '\u{c}' | '\r')
    }

    /// The declared type SQLite reports for a column whose type is written `type_sql`
    /// (`sqlite3AddColumn`): a fully quoted type unquoted, a standard type name (`int`,
    /// `text`…) in upper case, else `sqlite3Dequote`. (SQLite also cuts a trailing
    /// `GENERATED ALWAYS` from the type: the reader refuses the types where that could
    /// matter, so it is not emulated here.)
    fn sqlite_type(type_sql: &str) -> String {
        let mut t = type_sql.as_bytes();
        let is_quote = |b: u8| matches!(b, b'\'' | b'"' | b'`' | b'[');
        if t.len() >= 2 && is_quote(t[0]) && !t[1..t.len() - 1].iter().any(|&b| is_quote(b)) {
            t = &t[1..t.len() - 1];
        }
        for std in ["INT", "INTEGER", "REAL", "TEXT", "BLOB", "ANY"] {
            if t.eq_ignore_ascii_case(std.as_bytes()) {
                return std.to_string();
            }
        }
        let close = match t.first() {
            Some(b'\'') => b'\'',
            Some(b'"') => b'"',
            Some(b'`') => b'`',
            Some(b'[') => b']',
            _ => return String::from_utf8_lossy(t).into_owned(),
        };
        let mut out = Vec::new();
        let mut i = 1;
        while i < t.len() {
            if t[i] == close {
                if t.get(i + 1) == Some(&close) {
                    out.push(close);
                    i += 2;
                    continue;
                }
                break;
            }
            out.push(t[i]);
            i += 1;
        }
        String::from_utf8_lossy(&out).into_owned()
    }

    /// The default SQLite keeps for a `DEFAULT` constraint (`sqlite3AddDefaultValue`): the
    /// text of the value, inside its parentheses when it has them, spaces trimmed.
    fn sqlite_default(sql: &str) -> String {
        let toks: Vec<Tok> = lex(sql)
            .unwrap()
            .into_iter()
            .filter(|t| !t.kind.trivia())
            .collect();
        let at = toks
            .iter()
            .position(|t| {
                t.kind == Kind::Word && sql[t.start..t.end].eq_ignore_ascii_case("DEFAULT")
            })
            .unwrap();
        let first = toks[at + 1];
        let last = toks[toks.len() - 1];
        let value = if first.kind == Kind::LParen && last.kind == Kind::RParen {
            &sql[first.end..last.start]
        } else {
            &sql[first.start..last.end]
        };
        value.trim_matches(is_sqlite_space).to_string()
    }

    /// The reader and SQLite agree on the columns of `text`.
    fn assert_reads_like_sqlite(ct: &CreateTable, shape: &Shape, text: &str) {
        let mine = columns(ct);
        let theirs: Vec<&str> = shape.columns.iter().map(|c| c.name.as_str()).collect();
        let mine_names: Vec<&str> = mine.iter().map(|c| c.name.as_str()).collect();
        assert_eq!(mine_names, theirs, "column names of {text:?}");
        for (c, info) in mine.iter().zip(&shape.columns) {
            let ks = kinds(c);
            assert_eq!(
                sqlite_type(&c.type_sql),
                info.ty,
                "type of {:?} in {text:?}",
                c.name
            );
            assert_eq!(
                ks.contains(&Generated),
                info.hidden >= 2,
                "generated {:?} in {text:?}",
                c.name
            );
            let dflt = c
                .constraints
                .iter()
                .rev()
                .find(|k| k.kind == Default)
                .map(|k| sqlite_default(&k.sql));
            assert_eq!(dflt, info.dflt, "default of {:?} in {text:?}", c.name);
            if ks.contains(&NotNull) {
                assert_eq!(info.notnull, 1, "NOT NULL of {:?} in {text:?}", c.name);
            } else if info.pk == 0 || !(shape.without_rowid || shape.strict) {
                assert_eq!(info.notnull, 0, "nullable {:?} in {text:?}", c.name);
            }
            if ks.contains(&PrimaryKey) {
                assert_eq!(info.pk, 1, "primary key {:?} in {text:?}", c.name);
            }
        }
    }

    /// Edits one column of `ct` (read from `sql`, which SQLite reads as `shape`) and checks
    /// that every other element keeps its exact text and that SQLite reads the rewrite as
    /// the same table with only that change.
    fn assert_edit(
        ct: &CreateTable,
        shape: &Shape,
        sql: &str,
        pos: usize,
        edit: impl FnOnce(&mut ColumnDef),
        expect: impl FnOnce(&mut Shape, &Shape),
    ) {
        let mut edited = ct.clone();
        let Item::Column(c) = &mut edited.items[pos] else {
            panic!("item {pos} is not a column")
        };
        edit(c);
        let text = edited.render(&edited.name_sql);
        let again = parse(&text).unwrap_or_else(|e| {
            panic!(
                "the rewrite of {sql:?} does not read: {}\n{text}",
                e.message
            )
        });
        assert_eq!(again.items.len(), ct.items.len(), "{text}");
        for (k, (a, b)) in ct.items.iter().zip(&again.items).enumerate() {
            if k != pos {
                assert_eq!(
                    a.text(),
                    b.text(),
                    "element {k} of {sql:?} changed:\n{text}"
                );
            }
        }
        let got = sqlite_reads(&text)
            .unwrap_or_else(|| panic!("SQLite refuses the rewrite of {sql:?}:\n{text}"));
        let mut want = shape.clone();
        expect(&mut want, &got);
        assert_eq!(
            got.columns, want.columns,
            "columns of the rewrite of {sql:?}:\n{text}"
        );
        assert_eq!(
            got.indexes, want.indexes,
            "indexes of the rewrite of {sql:?}:\n{text}"
        );
        assert_eq!(
            got.foreign_keys, want.foreign_keys,
            "keys of the rewrite of {sql:?}:\n{text}"
        );
    }

    /// Every kind of edit on one column (chosen by `rng`) of a definition SQLite reads.
    fn check_edits(rng: &mut Rng, ct: &CreateTable, shape: &Shape, sql: &str) {
        let cols = columns(ct);
        let j = rng.below(cols.len());
        let col = cols[j].clone();
        let pos = ct
            .items
            .iter()
            .position(|it| matches!(it, Item::Column(c) if *c == col))
            .unwrap();
        let ks = kinds(&col);
        let generated = ks.contains(&Generated);
        let pk = shape.columns[j].pk > 0;

        // The type, except a key column's: its type decides whether it aliases the rowid,
        // and so its index and that index's collation.
        if !pk {
            assert_edit(
                ct,
                shape,
                sql,
                pos,
                |c| c.set_type("TEXT").unwrap(),
                |s, _| s.columns[j].ty = "TEXT".into(),
            );
        }

        // Nullability.
        let had = ks.contains(&NotNull);
        assert_edit(
            ct,
            shape,
            sql,
            pos,
            |c| c.set_not_null(!had),
            |s, got| {
                // WITHOUT ROWID tables make their key columns NOT NULL, STRICT tables too
                // unless the key is the rowid: ask SQLite which.
                s.columns[j].notnull = match (had, pk) {
                    (false, _) => 1,
                    (true, true) if shape.without_rowid => 1,
                    (true, true) if shape.strict => got.columns[j].notnull,
                    (true, _) => 0,
                }
            },
        );

        // The default.
        if !generated {
            let (typed, kept) = *rng.pick(&[
                ("42", "42"),
                ("'x, (y)'", "'x, (y)'"),
                ("abs(-3)", "abs(-3)"),
                ("(7)", "7"),
                ("CURRENT_DATE", "CURRENT_DATE"),
                ("1 + 2", "1 + 2"),
                ("-5", "-5"),
            ]);
            assert_edit(
                ct,
                shape,
                sql,
                pos,
                |c| c.set_default(Some(typed)).unwrap(),
                |s, _| s.columns[j].dflt = Some(kept.into()),
            );
            assert_edit(
                ct,
                shape,
                sql,
                pos,
                |c| c.set_default(None).unwrap(),
                |s, _| s.columns[j].dflt = None,
            );
        }

        // Dropping it (never a key column: the generator refuses those).
        if !pk {
            let mut removed = ct.clone();
            match removed.remove_column(&col.name) {
                Ok(()) => {
                    let text = removed.render(&removed.name_sql);
                    let again = parse(&text).unwrap_or_else(|e| {
                        panic!(
                            "{sql:?} without {:?} does not read: {}\n{text}",
                            col.name, e.message
                        )
                    });
                    let before: Vec<String> = ct
                        .items
                        .iter()
                        .enumerate()
                        .filter(|(k, _)| *k != pos)
                        .map(|(_, it)| it.text().to_string())
                        .collect();
                    let after: Vec<String> =
                        again.items.iter().map(|it| it.text().to_string()).collect();
                    assert_eq!(after, before, "{text}");
                    let got = sqlite_reads(&text).unwrap_or_else(|| {
                        panic!("SQLite refuses {sql:?} without {:?}:\n{text}", col.name)
                    });
                    let mut want = shape.columns.clone();
                    want.remove(j);
                    assert_eq!(got.columns, want, "{text}");
                    let keys: Vec<_> = shape
                        .foreign_keys
                        .iter()
                        .filter(|(from, _)| !from.eq_ignore_ascii_case(&col.name))
                        .cloned()
                        .collect();
                    assert_eq!(got.foreign_keys, keys, "{text}");
                }
                Err(e) => {
                    assert_eq!(e.kind, ErrorKind::Invalid);
                    let plain = cols
                        .iter()
                        .filter(|c| !kinds(c).contains(&Generated))
                        .count();
                    assert!(
                        ct.mentions(&col.name) || cols.len() == 1 || (!generated && plain == 1),
                        "{:?} refused for no reason: {}",
                        col.name,
                        e.message
                    );
                    assert_eq!(removed, *ct, "a refused drop changes nothing");
                }
            }
        }

        // A new column.
        let mut pushed = ct.clone();
        pushed
            .push_column("\"added, (col)\" INTEGER DEFAULT 7".into())
            .unwrap();
        let text = pushed.render(&pushed.name_sql);
        let again = parse(&text).unwrap_or_else(|e| panic!("{}\n{text}", e.message));
        let at = ct
            .items
            .iter()
            .position(|it| matches!(it, Item::Constraint(_)))
            .unwrap_or(ct.items.len());
        let mut want: Vec<String> = ct.items.iter().map(|it| it.text().to_string()).collect();
        want.insert(at, "\"added, (col)\" INTEGER DEFAULT 7".into());
        let got: Vec<String> = again.items.iter().map(|it| it.text().to_string()).collect();
        assert_eq!(got, want, "{text}");
        let got = sqlite_reads(&text).unwrap_or_else(|| panic!("SQLite refuses:\n{text}"));
        let mut want = shape.columns.clone();
        want.push(ColInfo {
            name: "added, (col)".into(),
            ty: "INTEGER".into(),
            notnull: 0,
            dflt: Some("7".into()),
            pk: 0,
            hidden: 0,
        });
        assert_eq!(got.columns, want, "{text}");
        assert_eq!(got.indexes, shape.indexes, "{text}");
        assert_eq!(got.foreign_keys, shape.foreign_keys, "{text}");
    }

    // ---- The plan's tests -------------------------------------------------------------

    #[test]
    fn splits_columns_and_table_constraints() {
        let ct = assert_round_trip(
            "CREATE TABLE t (id INTEGER PRIMARY KEY, name TEXT NOT NULL, owner INT, \
             CONSTRAINT u UNIQUE (name, owner), CHECK (length(name) > 0), \
             FOREIGN KEY (owner) REFERENCES users (id) ON DELETE CASCADE)",
        );
        assert_eq!(ct.before_name, "CREATE TABLE ");
        assert_eq!(ct.name_sql, "t");
        assert_eq!(ct.options, "");
        assert_eq!(names(&ct), ["id", "name", "owner"]);
        let id = ct.column("ID").expect("names are read without case");
        assert_eq!(id.name_sql, "id");
        assert_eq!(id.type_sql, "INTEGER");
        assert_eq!(
            id.constraints,
            [ColumnConstraint {
                kind: PrimaryKey,
                sql: "PRIMARY KEY".into()
            }]
        );
        assert_eq!(kinds(ct.column("name").unwrap()), [NotNull]);
        assert!(ct.column("owner").unwrap().constraints.is_empty());

        let tcs = table_constraints(&ct);
        assert_eq!(tcs.len(), 3);
        assert_eq!(tcs[0].sql, "CONSTRAINT u UNIQUE (name, owner)");
        assert_eq!(tcs[0].columns, ["name", "owner"]);
        assert_eq!(tcs[1].sql, "CHECK (length(name) > 0)");
        assert!(tcs[1].columns.is_empty());
        assert!(tcs[1].mentions.iter().any(|m| m == "name"));
        assert_eq!(
            tcs[2].sql,
            "FOREIGN KEY (owner) REFERENCES users (id) ON DELETE CASCADE"
        );
        assert_eq!(tcs[2].columns, ["owner"]);
        // A key may reference the table itself: its referenced columns count as mentions.
        assert!(tcs[2].mentions.iter().any(|m| m == "owner"));
        assert!(tcs[2].mentions.iter().any(|m| m == "id"));
        assert!(!tcs[2].mentions.iter().any(|m| m == "users"));

        // SQLite allows table constraints without a comma between them: one element.
        let ct = assert_round_trip("CREATE TABLE t (a, b, PRIMARY KEY (a) UNIQUE (b))");
        assert_eq!(names(&ct), ["a", "b"]);
        let tcs = table_constraints(&ct);
        assert_eq!(tcs.len(), 1);
        assert_eq!(tcs[0].sql, "PRIMARY KEY (a) UNIQUE (b)");
        assert_eq!(tcs[0].columns, ["a", "b"]);
    }

    #[test]
    fn quoted_names_with_commas_parens_and_quotes() {
        let sql = r#"CREATE TABLE "my ""t""" ("a,b" INT, [x y] TEXT, `c``d` REAL, "q""uote" BLOB, 'it''s' NUMERIC, "p(1)" INT, prénom TEXT, [a"b] ANY)"#;
        let ct = assert_round_trip(sql);
        assert_eq!(ct.name_sql, r#""my ""t""""#);
        assert_eq!(
            names(&ct),
            [
                "a,b", "x y", "c`d", "q\"uote", "it's", "p(1)", "prénom", "a\"b"
            ]
        );
        assert_eq!(ct.column("A,B").unwrap().name_sql, "\"a,b\"");
        assert_eq!(ct.column("x y").unwrap().name_sql, "[x y]");
        assert_eq!(ct.column("c`d").unwrap().name_sql, "`c``d`");
        assert_eq!(ct.column("it's").unwrap().type_sql, "NUMERIC");
        assert!(
            ct.column("prÉnom").is_none(),
            "only ASCII letters fold, as in SQLite"
        );

        // A schema qualifier belongs to the name; comments in the head are kept.
        let ct = assert_round_trip("CREATE TABLE main . [t] /* x */ (a)");
        assert_eq!(ct.name_sql, "main . [t]");
        let ct = assert_round_trip("CREATE TEMP TABLE IF NOT EXISTS \"t\"(a)");
        assert_eq!(ct.before_name, "CREATE TEMP TABLE IF NOT EXISTS ");
        assert_eq!(ct.name_sql, "\"t\"");
    }

    #[test]
    fn comments_inside_the_body() {
        let sql = "CREATE TABLE t ( -- the table, (really)\n  a INT, /* a's, \"comment\" ) */\n  \
                   b TEXT -- b, last ')'\n  , c /* in, the ( middle */ INT NOT /* x */ NULL\n)";
        let ct = assert_round_trip(sql);
        assert_eq!(names(&ct), ["a", "b", "c"]);
        let c = ct.column("c").unwrap();
        assert_eq!(c.type_sql, "INT");
        assert_eq!(kinds(c), [NotNull]);
        assert_eq!(c.constraints[0].sql, "NOT /* x */ NULL");
        assert_eq!(
            column_text(&ct, "c"),
            "c /* in, the ( middle */ INT NOT /* x */ NULL"
        );
    }

    #[test]
    fn check_and_generated_expressions_with_nested_parens() {
        let ct = assert_round_trip(
            "CREATE TABLE t (a INT CHECK (a > 0 AND (a < 100 OR a IN (1, (2), 3))), \
             b TEXT CHECK (b <> ')' AND b <> '(,'), \
             c INT GENERATED ALWAYS AS ((a * 2) + length('(,)')) STORED, \
             d AS (abs(a)) VIRTUAL, \
             CHECK ((a, b) <> (1, ')')))",
        );
        assert_eq!(names(&ct), ["a", "b", "c", "d"]);
        let a = ct.column("a").unwrap();
        assert_eq!(
            a.constraints,
            [ColumnConstraint {
                kind: Check,
                sql: "CHECK (a > 0 AND (a < 100 OR a IN (1, (2), 3)))".into()
            }]
        );
        let c = ct.column("c").unwrap();
        assert_eq!(c.type_sql, "INT");
        assert_eq!(
            c.constraints,
            [ColumnConstraint {
                kind: Generated,
                sql: "GENERATED ALWAYS AS ((a * 2) + length('(,)')) STORED".into()
            }]
        );
        let d = ct.column("d").unwrap();
        assert_eq!(d.type_sql, "");
        assert_eq!(d.constraints[0].sql, "AS (abs(a)) VIRTUAL");
        let tcs = table_constraints(&ct);
        assert_eq!(tcs.len(), 1);
        assert_eq!(tcs[0].sql, "CHECK ((a, b) <> (1, ')'))");
        assert!(ct.mentions("a"));
        assert!(ct.mentions("b"));
        assert!(!ct.mentions("c"));
    }

    #[test]
    fn default_forms() {
        let ct = assert_round_trip(
            "CREATE TABLE t (a DEFAULT -1, b DEFAULT 's', c DEFAULT X'00', d DEFAULT (1 + 2), \
             e DEFAULT CURRENT_TIMESTAMP, f DEFAULT TRUE, g INT DEFAULT NULL NOT NULL, \
             h DEFAULT + 1.5, i DEFAULT \"x\", j DEFAULT 0x1F COLLATE NOCASE)",
        );
        for (name, sql) in [
            ("a", "DEFAULT -1"),
            ("b", "DEFAULT 's'"),
            ("c", "DEFAULT X'00'"),
            ("d", "DEFAULT (1 + 2)"),
            ("e", "DEFAULT CURRENT_TIMESTAMP"),
            ("f", "DEFAULT TRUE"),
            ("g", "DEFAULT NULL"),
            ("h", "DEFAULT + 1.5"),
            ("i", "DEFAULT \"x\""),
            ("j", "DEFAULT 0x1F"),
        ] {
            let c = ct.column(name).unwrap();
            assert_eq!(c.type_sql, if name == "g" { "INT" } else { "" });
            assert_eq!(c.constraints[0].kind, Default, "{name}");
            assert_eq!(c.constraints[0].sql, sql, "{name}");
        }
        assert_eq!(kinds(ct.column("g").unwrap()), [Default, NotNull]);
        assert_eq!(kinds(ct.column("j").unwrap()), [Default, Collate]);
    }

    #[test]
    fn table_options_without_rowid_and_strict() {
        for (sql, options) in [
            (
                "CREATE TABLE t (k TEXT PRIMARY KEY) WITHOUT ROWID",
                " WITHOUT ROWID",
            ),
            ("CREATE TABLE t (k INT) STRICT", " STRICT"),
            (
                "CREATE TABLE t (k ANY PRIMARY KEY) strict , without /* x */ rowid",
                " strict , without /* x */ rowid",
            ),
            ("CREATE TABLE t (k)", ""),
            ("CREATE TABLE t (k)\n", "\n"),
        ] {
            let ct = assert_round_trip(sql);
            assert_eq!(ct.options, options);
            assert_eq!(names(&ct), ["k"]);
        }
    }

    /// Real-world and twisted definitions; each is also run through SQLite, which must read
    /// it like the reader does, store it, and rewrite it on ADD COLUMN and RENAME COLUMN.
    const CORPUS: &[&str] = &[
        "CREATE TABLE t(a)",
        "CREATE TABLE seq_like(name,seq)",
        "CREATE TABLE \"app_migrations\" (\"id\" integer NOT NULL PRIMARY KEY AUTOINCREMENT, \
         \"app\" varchar(255) NOT NULL, \"name\" varchar(255) NOT NULL, \"applied\" datetime NOT NULL)",
        "CREATE TABLE [Track]\n(\n    [TrackId] INTEGER  NOT NULL,\n    [Name] NVARCHAR(200)  NOT NULL,\n    \
         [AlbumId] INTEGER,\n    [UnitPrice] NUMERIC(10,2)  NOT NULL,\n    \
         CONSTRAINT [PK_Track] PRIMARY KEY  ([TrackId]),\n    \
         FOREIGN KEY ([AlbumId]) REFERENCES [Album] ([AlbumId]) \n\t\tON DELETE NO ACTION ON UPDATE NO ACTION\n)",
        "CREATE TABLE `users` (\r\n  `id` INTEGER PRIMARY KEY,\r\n  `email` VARCHAR(191) NOT NULL UNIQUE,\r\n  \
         `created_at` TIMESTAMP DEFAULT CURRENT_TIMESTAMP\r\n)",
        "CREATE TABLE history (  id INTEGER PRIMARY KEY, url LONGVARCHAR, title LONGVARCHAR, \
         visit_count INTEGER DEFAULT 0, hidden INTEGER DEFAULT 0 NOT NULL, \
         frecency INTEGER DEFAULT -1 NOT NULL, guid TEXT)",
        "CREATE TABLE kv (k TEXT PRIMARY KEY, v BLOB) WITHOUT ROWID",
        "CREATE TABLE s (id INTEGER PRIMARY KEY, n INT NOT NULL, label TEXT) STRICT",
        "CREATE TABLE ws (k ANY PRIMARY KEY) strict, without rowid",
        "CREATE TABLE c ( -- the table, (really)\n  a INT, /* a's, \"comment\" ) */\n  b TEXT -- b, last ')'\n)",
        "CREATE TABLE \"we\"\"ird, (name)\" (\"a,b\" INT, [x y] TEXT, `c``d` REAL, 'str name' BLOB, \
         \"q\"\"uote\" NUMERIC, prénom TEXT, \"名前\" TEXT, 🙂 INT)",
        "CREATE TABLE e (a INT CHECK (a > 0 AND (a < 100 OR a IN (1, (2), 3))), \
         b TEXT DEFAULT ('x, (y)') CHECK (b <> ')'), \
         c INT GENERATED ALWAYS AS ((a * 2) + length('(,)')) STORED, d INT AS (abs(a)) VIRTUAL)",
        "CREATE TABLE d (a DEFAULT -1, b DEFAULT 's', c DEFAULT X'00ff', d DEFAULT (1 + 2), \
         e DEFAULT CURRENT_TIMESTAMP, f DEFAULT TRUE, g DEFAULT +1.5e3, h DEFAULT 0x1F, \
         i DEFAULT NULL, j DEFAULT \"dq\")",
        "CREATE TABLE k (a INTEGER CONSTRAINT pk PRIMARY KEY ASC ON CONFLICT ROLLBACK AUTOINCREMENT, \
         b TEXT CONSTRAINT nn NOT NULL ON CONFLICT REPLACE COLLATE NOCASE UNIQUE ON CONFLICT IGNORE, \
         c INT REFERENCES p (x) ON DELETE CASCADE ON UPDATE SET NULL MATCH FULL DEFERRABLE INITIALLY DEFERRED, \
         d INT NULL ON CONFLICT FAIL)",
        "CREATE TABLE tc (a, b, c, PRIMARY KEY (a, b DESC) UNIQUE (c COLLATE NOCASE) ON CONFLICT ABORT, \
         CHECK (a <> b) ON CONFLICT FAIL, \
         CONSTRAINT fk FOREIGN KEY (c) REFERENCES p (x) NOT DEFERRABLE INITIALLY IMMEDIATE)",
        "CREATE TEMP TABLE IF NOT EXISTS temp.\"t\" /* head */ (a)",
        "CREATE TABLE key (replace TEXT, temp DOUBLE PRECISION, always UNSIGNED BIG INT, \
         generated VARCHAR ( 10 ), key \"my type\")",
        "CREATE TABLE p (a INT, b INT, added TEXT DEFAULT 'x', PRIMARY KEY (a))",
        "CREATE TABLE\tx(a\tINT,b/**/TEXT,c VARCHAR/* len */(10))",
        "CREATE TABLE g (a INT, b INT GENERATED ALWAYS AS (a + 1) NOT NULL, c AS (b * 2) UNIQUE)",
    ];

    #[test]
    fn round_trip_is_identity() {
        assert!(CORPUS.len() >= 15);
        for &sql in CORPUS {
            let ct = assert_round_trip(sql);
            let shape = sqlite_reads(sql).unwrap_or_else(|| panic!("SQLite refuses {sql:?}"));
            assert_reads_like_sqlite(&ct, &shape, sql);
            // The text as SQLite stores it, and after SQLite's own rewrites.
            let stored = assert_round_trip(&shape.stored);
            assert_reads_like_sqlite(&stored, &shape, &shape.stored);
            let added = sqlite_reads_after(sql, |t| {
                format!("ALTER TABLE {t} ADD COLUMN \"new, col\" TEXT DEFAULT 'a (b)'")
            })
            .unwrap_or_else(|| panic!("SQLite cannot add a column to {sql:?}"));
            let ct = assert_round_trip(&added.stored);
            assert_reads_like_sqlite(&ct, &added, &added.stored);
            let first = &shape.columns[0].name;
            let renamed = sqlite_reads_after(sql, |t| {
                format!(
                    "ALTER TABLE {t} RENAME COLUMN \"{}\" TO \"re (named)\"",
                    first.replace('"', "\"\"")
                )
            })
            .unwrap_or_else(|| panic!("SQLite cannot rename a column of {sql:?}"));
            let ct = assert_round_trip(&renamed.stored);
            assert_reads_like_sqlite(&ct, &renamed, &renamed.stored);
        }
    }

    #[test]
    fn edits_touch_only_their_column() {
        let sql = "CREATE TABLE t (\n  id INTEGER PRIMARY KEY, -- the key\n  \
                   name VARCHAR(10) /* short */ NOT NULL,\n  note TEXT DEFAULT 'x, (y)'\n)";
        let mut ct = read(sql);
        ct.column_mut("NAME").unwrap().set_type("TEXT").unwrap();
        assert_eq!(
            ct.render(&ct.name_sql),
            "CREATE TABLE t (\n  id INTEGER PRIMARY KEY, -- the key\n  \
             name TEXT NOT NULL,\n  note TEXT DEFAULT 'x, (y)'\n)"
        );
        ct.column_mut("note")
            .unwrap()
            .set_default(Some("abs(-1)"))
            .unwrap();
        assert_eq!(
            ct.render("\"main\".\"t__tablemax_new\""),
            "CREATE TABLE \"main\".\"t__tablemax_new\" (\n  id INTEGER PRIMARY KEY, -- the key\n  \
             name TEXT NOT NULL,\n  note TEXT DEFAULT (abs(-1))\n)"
        );
        // Setting a part back to what it was gives the original text back.
        ct.column_mut("name")
            .unwrap()
            .set_type("VARCHAR(10)")
            .unwrap();
        ct.column_mut("note")
            .unwrap()
            .set_default(Some("'x, (y)'"))
            .unwrap();
        assert_eq!(ct.render(&ct.name_sql), sql);

        // A new name never sticks to the keyword before it.
        let ct = read("CREATE TABLE\"t\"(a)");
        assert_eq!(ct.render(&ct.name_sql), "CREATE TABLE\"t\"(a)");
        assert_eq!(ct.render("x"), "CREATE TABLE x(a)");
    }

    #[test]
    fn set_not_null_replaces_null_clauses_and_their_conflict_clause() {
        let mut ct = read(
            "CREATE TABLE t (a INT NULL ON CONFLICT IGNORE DEFAULT 0, \
             b INT CONSTRAINT nn NOT NULL ON CONFLICT REPLACE COLLATE NOCASE, c INT, \
             d INT NOT NULL NULL, e INT DEFAULT 1 NULL)",
        );
        ct.column_mut("a").unwrap().set_not_null(true);
        assert_eq!(column_text(&ct, "a"), "a INT NOT NULL DEFAULT 0");
        ct.column_mut("b").unwrap().set_not_null(false);
        assert_eq!(column_text(&ct, "b"), "b INT COLLATE NOCASE");
        ct.column_mut("c").unwrap().set_not_null(true);
        assert_eq!(column_text(&ct, "c"), "c INT NOT NULL");
        ct.column_mut("d").unwrap().set_not_null(true);
        assert_eq!(column_text(&ct, "d"), "d INT NOT NULL");
        ct.column_mut("e").unwrap().set_not_null(true);
        assert_eq!(column_text(&ct, "e"), "e INT DEFAULT 1 NOT NULL");
        assert_eq!(
            ct.render(&ct.name_sql),
            "CREATE TABLE t (a INT NOT NULL DEFAULT 0, b INT COLLATE NOCASE, c INT NOT NULL, \
             d INT NOT NULL, e INT DEFAULT 1 NOT NULL)"
        );

        // A column that already has its one NOT NULL keeps it, conflict clause included.
        let sql = "CREATE TABLE t (b INT NOT NULL ON CONFLICT REPLACE)";
        let mut ct = read(sql);
        ct.column_mut("b").unwrap().set_not_null(true);
        assert_eq!(ct.render(&ct.name_sql), sql);
    }

    #[test]
    fn remove_column_named_elsewhere_is_refused() {
        let sql = "CREATE TABLE t (a INT, b INT CHECK (b > a), c AS (a + 1), \
                   d INT REFERENCES t (e), e INT, f INT, g INT, h INT, \
                   UNIQUE (f), CHECK (g <> 0), FOREIGN KEY (d) REFERENCES t (\"H\"))";
        for name in ["a", "E", "f", "g", "h", "d"] {
            let mut ct = read(sql);
            let err = ct.remove_column(name).expect_err(name);
            assert_eq!(err.kind, ErrorKind::Invalid);
            assert!(
                err.message.contains(&format!("\"{name}\"")),
                "{}",
                err.message
            );
            assert_eq!(
                ct.render(&ct.name_sql),
                sql,
                "a refused drop changes nothing"
            );
        }
        // Its own CHECK and generated expression go with it.
        let mut ct = read(sql);
        ct.remove_column("B").unwrap();
        ct.remove_column("c").unwrap();
        assert_eq!(
            ct.render(&ct.name_sql),
            "CREATE TABLE t (a INT, d INT REFERENCES t (e), e INT, f INT, g INT, h INT, \
             UNIQUE (f), CHECK (g <> 0), FOREIGN KEY (d) REFERENCES t (\"H\"))"
        );

        let mut ct = read("CREATE TABLE t (a)");
        assert!(ct.remove_column("a").is_err(), "a table keeps one column");
        let mut ct = read("CREATE TABLE t (a INT, b AS (1), c AS (2))");
        assert!(
            ct.remove_column("a").is_err(),
            "a table keeps a column that is not generated"
        );
        ct.remove_column("b").unwrap();
        assert!(ct.remove_column("zz").is_err(), "unknown column");

        // A column goes with its line and the comment at the end of it.
        let sql = "CREATE TABLE t (\n  a INT, -- the a\n  b INT, -- the b\n  c INT -- the c\n)";
        for (name, want) in [
            (
                "a",
                "CREATE TABLE t (\n  b INT, -- the b\n  c INT -- the c\n)",
            ),
            (
                "b",
                "CREATE TABLE t (\n  a INT, -- the a\n  c INT -- the c\n)",
            ),
            (
                "c",
                "CREATE TABLE t (\n  a INT, -- the a\n  b INT -- the b\n)",
            ),
        ] {
            let mut ct = read(sql);
            ct.remove_column(name).unwrap();
            assert_eq!(ct.render(&ct.name_sql), want);
        }
        for (name, want) in [
            ("a", "CREATE TABLE t (b, c)"),
            ("b", "CREATE TABLE t (a, c)"),
            ("c", "CREATE TABLE t (a, b)"),
        ] {
            let mut ct = read("CREATE TABLE t (a, b, c)");
            ct.remove_column(name).unwrap();
            assert_eq!(ct.render(&ct.name_sql), want);
        }
        let mut ct = read("CREATE TABLE t (\n  a INT,\n  b INT\n)");
        ct.remove_column("b").unwrap();
        assert_eq!(ct.render(&ct.name_sql), "CREATE TABLE t (\n  a INT\n)");
    }

    #[test]
    fn push_column_goes_before_table_constraints() {
        let mut ct = read("CREATE TABLE t (\n  a INT,\n  b TEXT,\n  PRIMARY KEY (a)\n)");
        ct.push_column("\"c\" REAL NOT NULL DEFAULT 0".into())
            .unwrap();
        assert_eq!(
            ct.render(&ct.name_sql),
            "CREATE TABLE t (\n  a INT,\n  b TEXT,\n  \"c\" REAL NOT NULL DEFAULT 0,\n  PRIMARY KEY (a)\n)"
        );
        assert_eq!(kinds(ct.column("c").unwrap()), [NotNull, Default]);

        let mut ct = read("CREATE TABLE t (a INT, b TEXT)");
        ct.push_column("c".into()).unwrap();
        assert_eq!(ct.render(&ct.name_sql), "CREATE TABLE t (a INT, b TEXT, c)");

        let mut ct = read("CREATE TABLE t (\n  a INT, -- the a\n  b TEXT -- the b\n)");
        ct.push_column("c INT".into()).unwrap();
        assert_eq!(
            ct.render(&ct.name_sql),
            "CREATE TABLE t (\n  a INT, -- the a\n  b TEXT, -- the b\n  c INT\n)"
        );

        let mut ct = read("CREATE TABLE t (\r\n  a INT,\r\n  UNIQUE (a)\r\n)");
        ct.push_column("b".into()).unwrap();
        assert_eq!(
            ct.render(&ct.name_sql),
            "CREATE TABLE t (\r\n  a INT,\r\n  b,\r\n  UNIQUE (a)\r\n)"
        );

        let sql = "CREATE TABLE t (a INT, UNIQUE (a))";
        for bad in [
            "d INT, e INT",
            "A TEXT",
            "x INT -- c",
            "x INT /* c */",
            "x INT)",
            "x INT; DROP TABLE t",
            "PRIMARY KEY (a)",
            "",
            "x INT CHECK (x > 0",
        ] {
            let mut ct = read(sql);
            let err = ct.push_column(bad.into()).expect_err(bad);
            assert_eq!(err.kind, ErrorKind::Invalid);
            assert_eq!(ct.render(&ct.name_sql), sql);
        }
    }

    #[test]
    fn set_type_and_default_take_only_one_fragment() {
        let mut ct = read("CREATE TABLE t (a INT, b)");
        let a = ct.column_mut("a").unwrap();
        for bad in [
            "INT, c INT",
            "INT) --",
            "INT NOT NULL",
            "INT; DROP TABLE t",
            "INT /* x */",
            "INT -- x",
            "(10)",
            "INT(10) X",
            "'unterminated",
            "INT DEFAULT 1",
            "VERY LONG TYPE ALWAYS",
        ] {
            assert!(a.set_type(bad).is_err(), "{bad}");
        }
        a.set_type("INT ALWAYS").unwrap();
        a.set_type("  NUMERIC(10, 2) ").unwrap();
        assert_eq!(a.type_sql, "NUMERIC(10, 2)");
        a.set_type("").unwrap();
        assert_eq!(column_text(&ct, "a"), "a");

        let b = ct.column_mut("b").unwrap();
        for bad in [
            "1, 2",
            "1) NOT NULL",
            "",
            " ",
            "1; DROP",
            "1 -- x",
            "/* x */ 1",
            "(1",
            "1)",
        ] {
            assert!(b.set_default(Some(bad)).is_err(), "{bad}");
        }
        for (typed, sql) in [
            ("datetime('now')", "DEFAULT (datetime('now'))"),
            ("'it''s'", "DEFAULT 'it''s'"),
            ("-1", "DEFAULT -1"),
            ("(1 + 2)", "DEFAULT (1 + 2)"),
            ("1 + 2", "DEFAULT (1 + 2)"),
            ("CURRENT_TIMESTAMP", "DEFAULT CURRENT_TIMESTAMP"),
            ("NULL", "DEFAULT NULL"),
            ("x'00'", "DEFAULT x'00'"),
        ] {
            b.set_default(Some(typed)).unwrap();
            assert_eq!(b.constraints.len(), 1);
            assert_eq!(b.constraints[0].kind, Default);
            assert_eq!(b.constraints[0].sql, sql);
        }
        b.set_default(None).unwrap();
        assert!(b.constraints.is_empty());
    }

    #[test]
    fn mentions_identifier_ignores_strings_and_comments() {
        let sql = "SELECT 'price', \"cost\" /* price */ -- price\n FROM t";
        assert!(!mentions_identifier(sql, "price"));
        assert!(mentions_identifier(sql, "COST"));
        assert!(mentions_identifier("SELECT [Price] FROM t", "price"));
        assert!(mentions_identifier("SELECT `a``b` FROM t", "a`b"));
        assert!(mentions_identifier("SELECT t.price FROM t", "price"));
        assert!(mentions_identifier(
            "CREATE TRIGGER tr AFTER UPDATE OF price ON t BEGIN SELECT 1; END",
            "price"
        ));
        assert!(!mentions_identifier("SELECT prices, x'00' FROM t", "price"));
        // Text it cannot read counts as naming everything (a false mention only refuses).
        assert!(mentions_identifier("SELECT 'unterminated", "x"));
    }

    #[test]
    fn refuses_what_it_cannot_read() {
        for sql in [
            "",
            "   ",
            "-- just a comment\n",
            "CREATE VIRTUAL TABLE v USING fts5(a, b)",
            "CREATE INDEX i ON t (a)",
            "CREATE TABLE t AS SELECT 1 AS a",
            "CREATE TABLE t",
            "CREATE TABLE a.b.c (x)",
            "CREATE TABLE t (a",
            "CREATE TABLE t (a))",
            "CREATE TABLE t (a, 'b)",
            "CREATE TABLE t (a \"b)",
            "CREATE TABLE t (a [b)",
            "CREATE TABLE t (a `b)",
            "CREATE TABLE t (a /* b)",
            "CREATE TABLE t (a DEFAULT X'00)",
            "CREATE TABLE t (a) -- ends in a comment",
            "CREATE TABLE t ()",
            "CREATE TABLE t (a,)",
            "CREATE TABLE t (a,, b)",
            "CREATE TABLE t (PRIMARY KEY (a))",
            "CREATE TABLE t (a, PRIMARY KEY (a), b)",
            "CREATE TABLE t (a); DROP TABLE x",
            "CREATE TABLE t (a);",
            "CREATE TABLE t (a) WITHOUT ROWID STRICT",
            "CREATE TABLE t (a) WITHOUT \"rowid\"",
            "CREATE TABLE t (a) WITHOUT ROWID,",
            "CREATE TABLE t (a) FOO",
            "CREATE TABLE t (a INT) AS SELECT 1",
            "CREATE TABLE t (a INT)\0 junk",
            "CREATE TABLE t (a\u{1} INT)",
            // SQLite accepts these, but where the name or clause applies is unclear.
            "CREATE TABLE t (a INT CONSTRAINT c)",
            "CREATE TABLE t (a INT, CONSTRAINT c)",
            "CREATE TABLE t (a INT DEFERRABLE INITIALLY DEFERRED)",
            "CREATE TABLE t (a INT REFERENCES p NOT NULL DEFERRABLE)",
            "CREATE TABLE t (a INT GENERATED /* x */ ALWAYS AS (1))",
            "CREATE TABLE t (a TEXT /* int */ GENERATED ALWAYS AS (1))",
            "CREATE TABLE t (a TEXT -- int\n GENERATED ALWAYS AS (1))",
            "CREATE TABLE t (a VERYLONGTYPEALWAYS)",
            "CREATE TABLE t (c INTGENERATED ALWAYS GENERATED ALWAYS AS (1))",
            // Not SQLite.
            "CREATE TABLE t (a VARCHAR(10) BINARY)",
            "CREATE TABLE t (a INT CHECK a > 0)",
            "CREATE TABLE t (a INT GENERATED ALWAYS)",
            "CREATE TABLE t (a INT PRIMARY)",
            "CREATE TABLE t (a INT NOT DEFERRED)",
            "CREATE TABLE t (a INT NOT NULL ON CONFLICT)",
            "CREATE TABLE t (a INT UNIQUE (a))",
            "CREATE TABLE t (a, UNIQUE (a + 1))",
            "CREATE TABLE t (a, PRIMARY KEY ())",
            "CREATE TABLE t (a, FOREIGN KEY (a) REFERENCES)",
            "CREATE TABLE t (a, FOREIGN KEY (a) REFERENCES p ON CONFLICT ABORT)",
            "CREATE TABLE t (a REFERENCES p ON DELETE EXPLODE)",
            "CREATE TABLE t (a DEFAULT)",
            "CREATE TABLE t (a DEFAULT NOT NULL)",
            "CREATE TABLE t (a DEFAULT - - 1)",
            "CREATE TABLE t (a.b INT)",
            "CREATE TABLE t (a INT, b INT DEFAULT 1 2)",
            "CREATE TABLE t (a (10))",
        ] {
            let err = parse(sql).expect_err(sql);
            assert_eq!(err.kind, ErrorKind::Invalid, "{sql:?}");
            assert!(err.message.starts_with(REFUSED), "{sql:?}: {}", err.message);
        }
    }

    // ---- Seeded generator of odd definitions -----------------------------------------

    /// splitmix64: a small seeded generator, so that a failure replays from its seed.
    struct Rng(u64);

    impl Rng {
        fn next(&mut self) -> u64 {
            self.0 = self.0.wrapping_add(0x9E37_79B9_7F4A_7C15);
            let mut z = self.0;
            z = (z ^ (z >> 30)).wrapping_mul(0xBF58_476D_1CE4_E5B9);
            z = (z ^ (z >> 27)).wrapping_mul(0x94D0_49BB_1331_11EB);
            z ^ (z >> 31)
        }

        fn below(&mut self, n: usize) -> usize {
            (self.next() % n.max(1) as u64) as usize
        }

        fn one_in(&mut self, n: usize) -> bool {
            self.below(n) == 0
        }

        fn pick<'a, T>(&mut self, items: &'a [T]) -> &'a T {
            &items[self.below(items.len())]
        }

        fn shuffle<T>(&mut self, items: &mut [T]) {
            for i in (1..items.len()).rev() {
                let j = self.below(i + 1);
                items.swap(i, j);
            }
        }
    }

    /// Between two words: never empty.
    const SEPS: &[&str] = &[
        " ",
        "  ",
        "\n",
        "\n    ",
        "\t",
        "\r\n  ",
        "/**/",
        " /* a, (b) 'c' \"d\" */ ",
        " -- e, (f) 'g\n  ",
        " /* two\nlines ) */ ",
    ];
    /// Next to punctuation: may be empty.
    const GAPS: &[&str] = &["", "", " ", "\n  ", " -- h, (i)\n", "/* j, ) */"];
    /// Column names: (name, may be written bare).
    const NAMES: &[(&str, bool)] = &[
        ("id", true),
        ("name", true),
        ("price", true),
        ("prénom", true),
        ("名前", true),
        ("key", true),
        ("replace", true),
        ("temp", true),
        ("always", true),
        ("generated", true),
        ("🙂", true),
        ("a,b", false),
        ("x y", false),
        ("q\"uote", false),
        ("p(1)", false),
        ("it's", false),
        ("-- not a comment", false),
        ("/* nor this */", false),
        ("back`tick", false),
        ("br]acket", false),
        ("Select", false),
        ("check", false),
        ("primary", false),
        ("constraint", false),
        ("default", false),
    ];
    const TABLES: &[(&str, bool)] = &[
        ("t", true),
        ("tâble", true),
        ("my table", false),
        ("t(1)", false),
        ("ta,ble", false),
    ];
    const HEADS: &[&str] = &[
        "CREATE TABLE ",
        "CREATE TABLE IF NOT EXISTS ",
        "create table ",
        "CREATE TEMP TABLE ",
        "CREATE TABLE main.",
        "CREATE TEMPORARY TABLE temp.",
        "/* lead */ CREATE TABLE ",
    ];
    const TYPES: &[&str] = &[
        "",
        "INTEGER",
        "int",
        "TEXT",
        "VARCHAR(255)",
        "varchar ( 10 )",
        "DECIMAL(10, 2)",
        "NUMERIC(-1, +2)",
        "DOUBLE PRECISION",
        "UNSIGNED BIG INT",
        "\"quoted type\"",
        "'str type'",
        "[bracket type]",
        "JSON",
        "BLOB",
        "real",
        "key",
        "VARCHAR /* len */ (10)",
        "DOUBLE\n  PRECISION",
        "INT[]",
        "NATIVE CHARACTER(70)",
    ];
    const STRICT_TYPES: &[&str] = &[
        "INT", "INTEGER", "REAL", "TEXT", "BLOB", "ANY", "integer", "text",
    ];
    const CONFLICTS: &[&str] = &["ROLLBACK", "ABORT", "FAIL", "IGNORE", "REPLACE"];
    const DEFAULTS: &[&str] = &[
        "-1",
        "+ 1.5e3",
        "'it''s (a, b)'",
        "X'00ff'",
        "(1 + (2 * 3))",
        "CURRENT_TIMESTAMP",
        "TRUE",
        "NULL",
        "0x1F",
        "\"dq\"",
        "( 'x' || ')' )",
        "- 0.5",
    ];
    const COLLATIONS: &[&str] = &["NOCASE", "rtrim", "BINARY", "\"NOCASE\"", "'nocase'"];
    const CONSTRAINT_NAMES: &[&str] = &["c1", "\"c,2\"", "[c 3]", "`c4`", "'c5'"];
    const ACTIONS: &[&[&str]] = &[
        &["CASCADE"],
        &["SET", "NULL"],
        &["SET", "DEFAULT"],
        &["RESTRICT"],
        &["NO", "ACTION"],
    ];
    const DEFERS: &[&[&str]] = &[
        &["DEFERRABLE", "INITIALLY", "DEFERRED"],
        &["DEFERRABLE", "INITIALLY", "IMMEDIATE"],
        &["NOT", "DEFERRABLE"],
        &["DEFERRABLE"],
    ];

    fn sep(rng: &mut Rng) -> &'static str {
        rng.pick(SEPS)
    }

    fn gap(rng: &mut Rng) -> &'static str {
        rng.pick(GAPS)
    }

    fn words(rng: &mut Rng, ws: &[&str]) -> String {
        let mut out = String::new();
        for (i, w) in ws.iter().enumerate() {
            if i > 0 {
                out.push_str(sep(rng));
            }
            out.push_str(w);
        }
        out
    }

    fn quote(rng: &mut Rng, base: &str, bare_ok: bool, string_ok: bool) -> String {
        loop {
            match rng.below(5) {
                0 if bare_ok => return base.to_string(),
                1 => return format!("\"{}\"", base.replace('"', "\"\"")),
                2 if !base.contains(']') => return format!("[{base}]"),
                3 => return format!("`{}`", base.replace('`', "``")),
                4 if string_ok => return format!("'{}'", base.replace('\'', "''")),
                _ => {}
            }
        }
    }

    fn conflict(rng: &mut Rng) -> String {
        let r = *rng.pick(CONFLICTS);
        words(rng, &["ON", "CONFLICT", r])
    }

    fn expr(rng: &mut Rng, refs: &[String], depth: usize) -> String {
        let choices = if depth >= 3 { 3 } else { 8 };
        match rng.below(choices) {
            0 if !refs.is_empty() => rng.pick(refs).clone(),
            0 | 1 => rng.pick(&["1", "-2", "0x10", "1.5e3", "NULL"]).to_string(),
            2 => rng
                .pick(&[
                    "'a,b)'",
                    "'(('",
                    "'it''s'",
                    "X'00'",
                    "'-- no'",
                    "'/* no */'",
                    "')'",
                ])
                .to_string(),
            3 => format!("({}{})", gap(rng), expr(rng, refs, depth + 1)),
            4 => {
                let op = *rng.pick(&["+", "<>", "AND", "OR", "||", ">="]);
                format!(
                    "{}{}{op}{}{}",
                    expr(rng, refs, depth + 1),
                    sep(rng),
                    sep(rng),
                    expr(rng, refs, depth + 1)
                )
            }
            5 => format!(
                "{} IN ({}, ({}))",
                expr(rng, refs, depth + 1),
                expr(rng, refs, depth + 1),
                expr(rng, refs, depth + 1)
            ),
            6 => format!(
                "coalesce({},{}{})",
                expr(rng, refs, depth + 1),
                gap(rng),
                expr(rng, refs, depth + 1)
            ),
            _ => format!(
                "CASE WHEN {} THEN {} ELSE {} END",
                expr(rng, refs, depth + 1),
                expr(rng, refs, depth + 1),
                expr(rng, refs, depth + 1)
            ),
        }
    }

    fn references(rng: &mut Rng, columns: usize) -> String {
        let parent = *rng.pick(&["p", "\"p q\"", "[p]", "'p'"]);
        let mut s = format!("REFERENCES{}{parent}", sep(rng));
        if rng.one_in(2) {
            let cols: Vec<&str> = ["x", "y", "z"][..columns].to_vec();
            s += &format!("{}({})", gap(rng), cols.join(", "));
        }
        if rng.one_in(2) {
            let action = *rng.pick(ACTIONS);
            s += sep(rng);
            s += &words(rng, &["ON", "DELETE"]);
            s += sep(rng);
            s += &words(rng, action);
        }
        if rng.one_in(3) {
            let action = *rng.pick(ACTIONS);
            s += sep(rng);
            s += &words(rng, &["ON", "UPDATE"]);
            s += sep(rng);
            s += &words(rng, action);
        }
        if rng.one_in(4) {
            s += sep(rng);
            s += &words(rng, &["MATCH", "FULL"]);
        }
        if rng.one_in(3) {
            let defer = *rng.pick(DEFERS);
            s += sep(rng);
            s += &words(rng, defer);
        }
        s
    }

    /// A random non-empty subset of `from`, in random order.
    fn subset(rng: &mut Rng, from: &[usize], max: usize) -> Vec<usize> {
        let mut all = from.to_vec();
        rng.shuffle(&mut all);
        all.truncate(1 + rng.below(max.min(all.len())));
        all
    }

    struct Generated {
        sql: String,
        /// (name, type text, constraint kinds) of each column.
        columns: Vec<(String, String, Vec<ConstraintKind>)>,
        items: usize,
    }

    /// An odd but valid definition, and what the reader must find in it.
    fn generate(rng: &mut Rng) -> Generated {
        let strict = rng.one_in(5);
        let without_rowid = rng.one_in(5);
        let n = 1 + rng.below(6);
        let mut pool: Vec<usize> = (0..NAMES.len()).collect();
        let picked: Vec<(&str, bool)> = (0..n)
            .map(|_| {
                let k = rng.below(pool.len());
                NAMES[pool.swap_remove(k)]
            })
            .collect();
        let generated: Vec<bool> = (0..n).map(|j| j > 0 && rng.one_in(5)).collect();
        let plain: Vec<usize> = (0..n).filter(|&j| !generated[j]).collect();
        // The primary key: none, on a column, or in a table constraint.
        let pk_mode = if without_rowid {
            1 + rng.below(2)
        } else {
            rng.below(3)
        };
        let pk_column = (pk_mode == 1).then(|| *rng.pick(&plain));
        let refs: Vec<String> = picked
            .iter()
            .map(|(b, _)| quote(rng, b, false, false))
            .collect();
        let plain_refs: Vec<String> = plain.iter().map(|&j| refs[j].clone()).collect();

        let mut items = Vec::new();
        let mut expected = Vec::new();
        for (j, &(base, bare_ok)) in picked.iter().enumerate() {
            let mut sql = quote(rng, base, bare_ok, true);
            let ty = *rng.pick(if strict { STRICT_TYPES } else { TYPES });
            if !ty.is_empty() {
                sql += sep(rng);
                sql += ty;
            }
            let mut pieces: Vec<(ConstraintKind, String)> = Vec::new();
            if pk_column == Some(j) {
                let mut s = words(rng, &["PRIMARY", "KEY"]);
                let order = rng.below(3);
                if order > 0 {
                    s += sep(rng);
                    s += if order == 1 { "ASC" } else { "DESC" };
                }
                if rng.one_in(3) {
                    s += sep(rng);
                    s += &conflict(rng);
                }
                if ty.eq_ignore_ascii_case("INTEGER")
                    && order != 2
                    && !without_rowid
                    && rng.one_in(2)
                {
                    s += sep(rng);
                    s += "AUTOINCREMENT";
                }
                pieces.push((PrimaryKey, s));
            }
            if generated[j] {
                let mut s = if rng.one_in(2) {
                    "GENERATED ALWAYS AS".to_string()
                } else {
                    "AS".to_string()
                };
                s += &format!("{}({})", gap(rng), expr(rng, &plain_refs, 1));
                if rng.one_in(2) {
                    s += sep(rng);
                    s += rng.pick(&["STORED", "VIRTUAL", "stored"]);
                }
                pieces.push((Generated, s));
            }
            for _ in 0..rng.below(4) {
                let kind = *rng.pick(&[NotNull, Null, Unique, Check, Default, Collate, References]);
                if pieces.iter().any(|(k, _)| *k == kind)
                    || (generated[j] && matches!(kind, Default | References))
                {
                    continue;
                }
                let s = match kind {
                    NotNull | Null | Unique => {
                        let mut s = match kind {
                            NotNull => words(rng, &["NOT", "NULL"]),
                            Null => "NULL".to_string(),
                            _ => "UNIQUE".to_string(),
                        };
                        if rng.one_in(3) {
                            s += sep(rng);
                            s += &conflict(rng);
                        }
                        s
                    }
                    Check => format!("CHECK{}({})", gap(rng), expr(rng, &refs, 0)),
                    Default => format!("DEFAULT{}{}", sep(rng), rng.pick(DEFAULTS)),
                    Collate => format!("COLLATE{}{}", sep(rng), rng.pick(COLLATIONS)),
                    _ => references(rng, 1),
                };
                pieces.push((kind, s));
            }
            rng.shuffle(&mut pieces);
            for (_, s) in &pieces {
                // Only spaces between a type and GENERATED: the reader refuses a comment.
                sql += if s.starts_with("GENERATED") {
                    " "
                } else {
                    sep(rng)
                };
                if rng.one_in(4) {
                    sql += "CONSTRAINT";
                    sql += sep(rng);
                    sql += rng.pick(CONSTRAINT_NAMES);
                    sql += sep(rng);
                }
                sql += s;
            }
            let name = base.to_string();
            expected.push((
                name,
                ty.to_string(),
                pieces.iter().map(|(k, _)| *k).collect(),
            ));
            items.push(sql);
        }

        // Table constraints, with or without commas between them.
        let all: Vec<usize> = (0..n).collect();
        let mut tcs: Vec<String> = Vec::new();
        let entry = |rng: &mut Rng, j: usize, sorted: bool| {
            let (base, bare_ok) = picked[j];
            let mut s = quote(rng, base, bare_ok, true);
            if sorted && rng.one_in(3) {
                s += sep(rng);
                s += &words(rng, &["COLLATE", "NOCASE"]);
            }
            if sorted && rng.one_in(3) {
                s += sep(rng);
                s += rng.pick(&["ASC", "DESC"]);
            }
            s
        };
        if pk_mode == 2 {
            let cols = subset(rng, &plain, 3);
            let list: Vec<String> = cols.iter().map(|&j| entry(rng, j, true)).collect();
            let mut s = format!(
                "{}{}({})",
                words(rng, &["PRIMARY", "KEY"]),
                gap(rng),
                list.join(",")
            );
            if rng.one_in(3) {
                s += sep(rng);
                s += &conflict(rng);
            }
            tcs.push(s);
        }
        for _ in 0..rng.below(3) {
            let s = match rng.below(3) {
                0 => {
                    let cols = subset(rng, &all, 3);
                    let list: Vec<String> = cols.iter().map(|&j| entry(rng, j, true)).collect();
                    let mut s = format!(
                        "UNIQUE{}({})",
                        gap(rng),
                        list.join(&format!(",{}", gap(rng)))
                    );
                    if rng.one_in(3) {
                        s += sep(rng);
                        s += &conflict(rng);
                    }
                    s
                }
                1 => {
                    let mut s = format!("CHECK{}({})", gap(rng), expr(rng, &refs, 0));
                    if rng.one_in(4) {
                        s += sep(rng);
                        s += &conflict(rng);
                    }
                    s
                }
                _ => {
                    let cols = subset(rng, &plain, 3);
                    let list: Vec<String> = cols.iter().map(|&j| entry(rng, j, false)).collect();
                    format!(
                        "{}{}({}){}{}",
                        words(rng, &["FOREIGN", "KEY"]),
                        gap(rng),
                        list.join(", "),
                        sep(rng),
                        references(rng, cols.len())
                    )
                }
            };
            let s = if rng.one_in(3) {
                format!(
                    "CONSTRAINT{}{}{}{s}",
                    sep(rng),
                    rng.pick(CONSTRAINT_NAMES),
                    sep(rng)
                )
            } else {
                s
            };
            tcs.push(s);
        }
        let mut item_count = items.len();
        if let Some((first, rest)) = tcs.split_first() {
            let mut group = first.clone();
            for tc in rest {
                if rng.one_in(3) {
                    group += sep(rng);
                } else {
                    items.push(group);
                    group = String::new();
                }
                group += tc;
            }
            items.push(group);
            item_count = items.len();
        }

        let mut sql = rng.pick(HEADS).to_string();
        let (table, bare_ok) = *rng.pick(TABLES);
        sql += &quote(rng, table, bare_ok, true);
        sql += gap(rng);
        sql += "(";
        for (k, item) in items.iter().enumerate() {
            if k > 0 {
                sql += gap(rng);
                sql += ",";
            }
            sql += gap(rng);
            sql += item;
        }
        sql += gap(rng);
        sql += ")";
        let mut options = Vec::new();
        let case = |rng: &mut Rng, w: &str| {
            if rng.one_in(3) {
                w.to_lowercase()
            } else {
                w.to_string()
            }
        };
        if without_rowid {
            let (a, b) = (case(rng, "WITHOUT"), case(rng, "ROWID"));
            options.push(words(rng, &[a.as_str(), b.as_str()]));
        }
        if strict {
            options.push(case(rng, "STRICT"));
        }
        rng.shuffle(&mut options);
        for (k, o) in options.iter().enumerate() {
            sql += if k == 0 { sep(rng) } else { gap(rng) };
            if k > 0 {
                sql += ",";
                sql += gap(rng);
            }
            sql += o;
        }
        if rng.one_in(4) {
            sql += gap(rng);
        }
        Generated {
            sql,
            columns: expected,
            items: item_count,
        }
    }

    #[test]
    fn seeded_odd_definitions_round_trip_and_read_like_sqlite() {
        let total = 1000;
        let mut accepted = 0;
        for seed in 0..total {
            let mut rng = Rng(seed);
            let g = generate(&mut rng);
            let ct =
                parse(&g.sql).unwrap_or_else(|e| panic!("seed {seed}: {}\n{}", e.message, g.sql));
            assert_eq!(ct.render(&ct.name_sql), g.sql, "seed {seed}");
            assert_eq!(ct.items.len(), g.items, "seed {seed}:\n{}", g.sql);
            let got: Vec<(String, String, Vec<ConstraintKind>)> = columns(&ct)
                .iter()
                .map(|c| (c.name.clone(), c.type_sql.clone(), kinds(c)))
                .collect();
            assert_eq!(got, g.columns, "seed {seed}:\n{}", g.sql);
            let Some(shape) = sqlite_reads(&g.sql) else {
                continue;
            };
            accepted += 1;
            assert_reads_like_sqlite(&ct, &shape, &g.sql);
            let stored = assert_round_trip(&shape.stored);
            assert_reads_like_sqlite(&stored, &shape, &shape.stored);
            check_edits(&mut rng, &ct, &shape, &g.sql);
        }
        assert!(
            accepted * 10 >= total * 9,
            "SQLite read only {accepted} of {total} generated definitions"
        );
    }

    /// Characters and words that break a definition in interesting places.
    const NASTY: &[&str] = &[
        "(",
        ")",
        ",",
        "'",
        "\"",
        "[",
        "]",
        "`",
        "--",
        "/*",
        "*/",
        ";",
        "\0",
        "\n",
        " ",
        "é",
        "x'",
        "NOT ",
        " NULL",
        " CONSTRAINT c",
        " DEFAULT",
        " AS ",
        "GENERATED ALWAYS",
        " PRIMARY KEY",
        "CHECK (",
        " WITHOUT ROWID",
        ", STRICT",
        ", ",
        " DEFERRABLE",
        " ON CONFLICT",
        " REFERENCES p",
        "0x",
        "1e",
        "$",
        "?",
        "\u{a0}",
        "\r",
        "\u{1}",
        "a",
        "[x]",
        "'s'",
        "/**/",
        "-- c\n",
        "(1)",
        "x INT",
    ];

    fn mutate(rng: &mut Rng, text: &str) -> String {
        let mut chars: Vec<char> = text.chars().collect();
        for _ in 0..1 + rng.below(3) {
            let len = chars.len();
            match rng.below(5) {
                0 if len > 0 => {
                    let a = rng.below(len);
                    let b = (a + 1 + rng.below(6)).min(len);
                    chars.drain(a..b);
                }
                1 if len > 0 => {
                    let a = rng.below(len);
                    let b = (a + 1 + rng.below(12)).min(len);
                    let copy = chars[a..b].to_vec();
                    let at = rng.below(len + 1);
                    chars.splice(at..at, copy);
                }
                2 if len > 0 && rng.one_in(4) => chars.truncate(rng.below(len)),
                _ => {
                    let at = rng.below(len + 1);
                    let s = *rng.pick(NASTY);
                    chars.splice(at..at, s.chars());
                }
            }
        }
        chars.into_iter().collect()
    }

    #[test]
    fn mutated_definitions_never_panic_and_read_like_sqlite() {
        let mut total = 0;
        let mut both = 0;
        for seed in 0..500u64 {
            let mut rng = Rng(seed ^ 0x5EED_0F0D_D17E_5A11);
            let base = if seed % 4 == 0 {
                rng.pick(CORPUS).to_string()
            } else {
                generate(&mut rng).sql
            };
            for _ in 0..4 {
                let text = mutate(&mut rng, &base);
                total += 1;
                match parse(&text) {
                    Ok(ct) => {
                        assert_eq!(ct.render(&ct.name_sql), text, "seed {seed}");
                        if let Some(shape) = sqlite_reads(&text) {
                            both += 1;
                            assert_reads_like_sqlite(&ct, &shape, &text);
                            check_edits(&mut rng, &ct, &shape, &text);
                        }
                    }
                    Err(e) => {
                        assert_eq!(e.kind, ErrorKind::Invalid, "{text:?}");
                        assert!(e.message.starts_with(REFUSED), "{text:?}: {}", e.message);
                    }
                }
            }
        }
        assert!(
            both * 10 >= total,
            "only {both} of {total} mutated texts were read by both"
        );
    }
}
