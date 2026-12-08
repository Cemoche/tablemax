//! Memory use of the export writers (`transfer::formats`), measured with a counting
//! allocator. This file is its own test binary, so the allocator counts nothing else, and
//! it holds ONE test, so no other test allocates meanwhile. No database.

use std::alloc::{GlobalAlloc, Layout, System};
use std::sync::atomic::{AtomicUsize, Ordering::Relaxed};

use tablemax_lib::driver::{Dialect, ObjectRef};
use tablemax_lib::transfer::file::CHUNK_BYTES;
use tablemax_lib::transfer::formats::{CsvEncoder, CsvOptions, InsertWriter, JsonArrayWriter};
use tablemax_lib::value::CellValue;

static LIVE: AtomicUsize = AtomicUsize::new(0);
static PEAK: AtomicUsize = AtomicUsize::new(0);

fn grew(by: usize) {
    let live = LIVE.fetch_add(by, Relaxed) + by;
    PEAK.fetch_max(live, Relaxed);
}

struct Counting;

// SAFETY: every call is passed to the system allocator unchanged; only sizes are counted.
unsafe impl GlobalAlloc for Counting {
    unsafe fn alloc(&self, layout: Layout) -> *mut u8 {
        let p = unsafe { System.alloc(layout) };
        if !p.is_null() {
            grew(layout.size());
        }
        p
    }

    unsafe fn alloc_zeroed(&self, layout: Layout) -> *mut u8 {
        let p = unsafe { System.alloc_zeroed(layout) };
        if !p.is_null() {
            grew(layout.size());
        }
        p
    }

    unsafe fn dealloc(&self, p: *mut u8, layout: Layout) {
        unsafe { System.dealloc(p, layout) };
        LIVE.fetch_sub(layout.size(), Relaxed);
    }

    unsafe fn realloc(&self, p: *mut u8, layout: Layout, new_size: usize) -> *mut u8 {
        // Counted as a new block beside the old one, what a move costs at worst: a buffer
        // regrown around a large value shows up as a second copy of it.
        grew(new_size);
        let q = unsafe { System.realloc(p, layout, new_size) };
        LIVE.fetch_sub(if q.is_null() { new_size } else { layout.size() }, Relaxed);
        q
    }
}

#[global_allocator]
static ALLOCATOR: Counting = Counting;

/// Runs `work`; the most bytes allocated at once meanwhile, above what was live before.
fn peak_of<T>(work: impl FnOnce() -> T) -> (T, usize) {
    let before = LIVE.load(Relaxed);
    PEAK.store(before, Relaxed);
    let out = work();
    (out, PEAK.load(Relaxed).saturating_sub(before))
}

/// Where the chunks of an export go: counted, then dropped (the file writer's place).
#[derive(Default)]
struct CountingSink {
    bytes: u64,
    chunks: u64,
    largest: usize,
}

impl CountingSink {
    fn write(&mut self, chunk: Vec<u8>) {
        self.bytes += chunk.len() as u64;
        self.chunks += 1;
        self.largest = self.largest.max(chunk.len());
    }
}

/// One export's buffer, flushed like the export loop does: a chunk leaves once it holds
/// `CHUNK_BYTES`.
struct Output {
    chunk: String,
    sink: CountingSink,
}

impl Output {
    fn new() -> Self {
        Self {
            chunk: String::with_capacity(CHUNK_BYTES + 1024),
            sink: CountingSink::default(),
        }
    }

    fn flush_if_full(&mut self) {
        if self.chunk.len() >= CHUNK_BYTES {
            self.flush();
        }
    }

    fn flush(&mut self) {
        let full = std::mem::replace(&mut self.chunk, String::with_capacity(CHUNK_BYTES + 1024));
        self.sink.write(full.into_bytes());
    }
}

const COLUMNS: [&str; 4] = ["id", "name", "note", "ok"];

/// Row `i` of a generated table: nothing of it exists before or after its turn.
fn row(i: u64) -> Vec<CellValue> {
    vec![
        CellValue::Int(i as i64),
        CellValue::Text(format!("name {i}")),
        CellValue::Null,
        CellValue::Bool(i.is_multiple_of(2)),
    ]
}

fn digits(i: u64) -> u64 {
    i.checked_ilog10().map_or(1, |d| d as u64 + 1)
}

/// 10 million rows through the three writers at once: every byte arrives, in chunks of
/// the planned size, and memory stays at a few chunks from the first row to the last.
fn ten_million_rows_stream_in_constant_memory() {
    const ROWS: u64 = 10_000_000;
    const PER_STATEMENT: u64 = 1000;
    let names: Vec<String> = COLUMNS.iter().map(|c| c.to_string()).collect();
    let table = ObjectRef {
        schema: Some("public".into()),
        name: "items".into(),
    };
    let head = r#"INSERT INTO "public"."items" ("id", "name", "note", "ok") VALUES"#;

    let csv = CsvEncoder::new(CsvOptions::default());
    let mut json = JsonArrayWriter::new();
    let mut insert = InsertWriter::new(
        Dialect::Postgres,
        &table,
        &names,
        PER_STATEMENT as u32,
        true,
    )
    .unwrap();
    let (mut csv_out, mut json_out, mut sql_out) = (Output::new(), Output::new(), Output::new());
    // What each file must hold, counted from the shape of a row (`d`: digits of `i`,
    // `b`: 4 for true / TRUE, 5 for false / FALSE).
    let (mut csv_want, mut json_want, mut sql_want) = (0u64, 0u64, 0u64);

    let ((), peak) = peak_of(|| {
        csv_out.chunk.push_str(&csv.start());
        csv_out.chunk.push_str(&csv.header(&names));
        csv_want += "id,name,note,ok\r\n".len() as u64;
        json_out.chunk.push_str(&JsonArrayWriter::start());
        json_want += 1;
        for i in 0..ROWS {
            let row = row(i);
            let (d, b) = (digits(i), if i.is_multiple_of(2) { 4 } else { 5 });

            // `<i>,name <i>,,<bool>` + CRLF.
            csv.write_row(&mut csv_out.chunk, &row).unwrap();
            csv_want += 2 * d + 10 + b;
            csv_out.flush_if_full();

            // The separator (`,` from the second object on), then five lines per object.
            json.write_object(&mut json_out.chunk, &names, &row)
                .unwrap();
            json_want += u64::from(i > 0) + 70 + 2 * d + b;
            json_out.flush_if_full();

            // `(<i>, 'name <i>', NULL, <BOOL>)`; the head and a line break before the
            // first row of a statement, `,` and a line break before the others, `;` and
            // a line break after the last.
            insert.write_row(&mut sql_out.chunk, &row).unwrap();
            sql_want += 19 + 2 * d + b;
            sql_want += match i % PER_STATEMENT {
                0 => head.len() as u64 + 1,
                _ => 2,
            };
            if i % PER_STATEMENT == PER_STATEMENT - 1 {
                sql_want += 2;
            }
            sql_out.flush_if_full();
        }
        json_out.chunk.push_str(&json.end());
        json_want += 3;
        insert.write_end(&mut sql_out.chunk);
        for out in [&mut csv_out, &mut json_out, &mut sql_out] {
            out.flush();
        }
    });

    for (name, out, want) in [
        ("csv", &csv_out, csv_want),
        ("json", &json_out, json_want),
        ("sql", &sql_out, sql_want),
    ] {
        assert_eq!(out.sink.bytes, want, "{name}: every byte of every row");
        assert!(out.sink.bytes > 200_000_000, "{name}: {}", out.sink.bytes);
        // A chunk leaves as soon as it is full: never more than one row past the size.
        assert!(
            out.sink.largest < CHUNK_BYTES + 1024,
            "{name}: a chunk of {}",
            out.sink.largest
        );
        assert!(
            out.sink.chunks >= want / (CHUNK_BYTES as u64 + 1024),
            "{name}"
        );
    }
    // Three chunk buffers, one more while a full one is handed over, and one row: the
    // same at row 10 and at row 10 million. (The files total about 1.5 GB.)
    assert!(
        peak < 8 * CHUNK_BYTES,
        "{peak} bytes allocated at once for a streamed export"
    );
}

/// A text of `len` bytes with every character a format escapes or quotes.
fn large_text(len: usize) -> String {
    let pattern =
        "plain text, a comma; it's \"quoted\", a \\ backslash,\ttab and\nline break. é漢 ";
    let mut text = String::with_capacity(len + pattern.len());
    while text.len() < len {
        text.push_str(pattern);
    }
    text
}

/// One very large value is copied once, into the output buffer: the buffer is sized for
/// it up front and is not regrown (and copied again) by what follows it on the row.
fn a_large_value_is_copied_once() {
    const LEN: usize = 8 * 1024 * 1024;
    let text = large_text(LEN);
    let names: [String; 2] = ["id".into(), "v".into()];
    let table = ObjectRef {
        schema: None,
        name: "t".into(),
    };
    let rows: [(&str, Vec<CellValue>); 3] = [
        (
            "text",
            vec![CellValue::Int(1), CellValue::Text(text.clone())],
        ),
        (
            "json",
            vec![
                CellValue::Int(1),
                CellValue::Json(format!("[ {} ]", serde_json::to_string(&text).unwrap())),
            ],
        ),
        (
            "bytes",
            vec![
                CellValue::Int(1),
                CellValue::Bytes {
                    len: LEN as u64,
                    hex_preview: "ab".repeat(LEN),
                },
            ],
        ),
    ];
    drop(text);

    for (kind, row) in &rows {
        let check = |format: &str, write: &mut dyn FnMut(&mut String)| {
            // The export's chunk buffer, with something of an earlier row in it.
            let mut out = String::with_capacity(CHUNK_BYTES + 1024);
            out.push_str("earlier row\n");
            let ((), peak) = peak_of(|| write(&mut out));
            assert!(out.len() > LEN, "{format} {kind}: {}", out.len());
            // The output itself, an eighth of headroom and small change. A second copy
            // (an intermediate string, or a buffer regrown half way) would double it.
            let allowed = out.len() + out.len() / 4;
            assert!(
                peak <= allowed,
                "{format} {kind}: {peak} bytes allocated at once to write {} bytes",
                out.len()
            );
        };

        let csv = CsvEncoder::new(CsvOptions::default());
        check("csv", &mut |out| csv.write_row(out, row).unwrap());

        let mut json = JsonArrayWriter::new();
        check("json", &mut |out| {
            json.write_object(out, &names, row).unwrap();
        });

        for d in [Dialect::Postgres, Dialect::MySql, Dialect::SqlServer] {
            let mut insert = InsertWriter::new(d, &table, &names, 2, true).unwrap();
            check("sql", &mut |out| {
                insert.write_row(out, row).unwrap();
                insert
                    .write_row(out, &[CellValue::Int(2), CellValue::Null])
                    .unwrap();
            });
        }
    }
}

/// The only test of this binary (see the top of the file): its parts run one after the
/// other, so each measures its own allocations.
#[test]
fn export_writers_memory() {
    a_large_value_is_copied_once();
    ten_million_rows_stream_in_constant_memory();
}
