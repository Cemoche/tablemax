//! Explain of the page a collection tab shows: how the server runs that `find` (its winning
//! plan, the index it uses or a full collection scan, an in-memory sort) and what it cost
//! (documents and keys examined, documents returned, time).
//!
//! Read only, provably: the one command sent is `explain` of a `find`, built by
//! [`explain_command`] from the [`FindSpec`] the page itself is read with (`read_window`):
//! the same filter, sort (the user's, else `{_id: 1}` on a plain collection), projection,
//! collation, hint, skip, limit and `maxTimeMS`. The verbosity is [`VERBOSITY`]
//! (`executionStats`): the server runs the plan it picked to count what it examined, which
//! for a `find` is a read; it never explains an `aggregate`, so no `$out` or `$merge` can
//! run, and nothing the user types becomes a command (the query bar's text is parsed as
//! data, `$where` / `$function` / `$accumulator` refused, as for a page). `tests::
//! sends_only_the_explain_of_the_find` pins the command and every method this file calls
//! (an allow-list).
//!
//! Before it, like a page, the session asks once per collection whether `obj` is a plain
//! collection (`MongoSession::plain_collection`: a `listCollections` of that one name, kept
//! for the session), which decides the `{_id: 1}` sort.
//!
//! Bounded: `maxTimeMS` is sent at the top level of the `explain` (where the server enforces
//! it on the explain itself) and inside the explained `find` (the page's own); the client
//! waits at most that plus [`ANSWER_GRACE`], and the call races the collection's cancel
//! signal (`documents_cancel`). The command, and the driver's decoding of its reply (which
//! recurses once per level, at most `bson::nesting::MAX_NESTING` levels: a deeper reply is
//! an error of the driver, #619), run on a thread of their own with an
//! [`EXPLAIN_STACK_BYTES`] stack; a reply nested deeper than [`MAX_DOC_DEPTH`] is refused
//! there, before anything else reads it. The reply is the server's (a sharded cluster's is large): its plan is
//! walked without
//! recursion, at most [`MAX_PLAN_NODES`] documents and [`MAX_DOC_DEPTH`] levels, keeping at
//! most [`MAX_PLAN_STAGES`] stages and [`MAX_INDEXES`] index names, each text cut at
//! [`MAX_TEXT_CHARS`] and the cut flagged; counts that are missing, negative, not a number
//! or above 2^53 - 1 are `None`. The whole reply is shown as JSON only when its BSON is at
//! most [`MAX_RAW_BYTES`] (measured before any JSON is built), cut at [`MAX_RAW_JSON_BYTES`].

use std::time::Duration;

use mongodb::Database;
use mongodb::bson::{Bson, Document, RawDocumentBuf, doc};
use mongodb::options::{Hint, SelectionCriteria};
use serde::Serialize;

use super::MongoSession;
use super::bson_value::{Layout, relaxed_bounded};
use super::info::{count_of, cut_chars};
use super::query::{
    DocumentQuery, FindSpec, MAX_DOC_DEPTH, collection_name, compile, read_error, window,
};
use crate::driver::ObjectRef;
use crate::error::{AppError, AppResult, ErrorKind};

/// MongoDB error code of a run stopped at its `maxTimeMS`.
const MAX_TIME_MS_EXPIRED: i32 = 50;
/// How much the server says: the winning plan and what running it examined.
pub const VERBOSITY: &str = "executionStats";
/// How long past its `maxTimeMS` the client still waits for the reply.
const ANSWER_GRACE: Duration = Duration::from_secs(5);
/// A reply above this (BSON bytes, once the server's bookkeeping fields are left out) is not
/// written as JSON: the summary and the plan only.
pub const MAX_RAW_BYTES: usize = 4 * 1024 * 1024;
/// Longest JSON text of the reply sent to the interface.
pub const MAX_RAW_JSON_BYTES: usize = 512 * 1024;
/// Most documents of the plan walked.
pub const MAX_PLAN_NODES: usize = 100_000;
/// Most stages of the plan listed.
pub const MAX_PLAN_STAGES: usize = 200;
/// Most distinct index names listed (an `$or` uses several, so does a sharded cluster).
pub const MAX_INDEXES: usize = 16;
/// Longest stage or index name sent.
pub const MAX_TEXT_CHARS: usize = 1024;
/// Stack of the thread that runs the explain and decodes its reply: the driver decodes a
/// reply recursively, one frame per level (at most `bson::nesting::MAX_NESTING`), before
/// any check of ours can run. Address space only; what a normal reply uses is committed.
pub const EXPLAIN_STACK_BYTES: usize = 512 * 1024 * 1024;
/// Longest error message of an explain or an export: a server may quote the query.
pub const MAX_MESSAGE_CHARS: usize = 1000;
/// Fields of the reply that say nothing about the plan (cluster clock, server build and
/// parameters): left out of the JSON shown.
const BOOKKEEPING: [&str; 5] = [
    "$clusterTime",
    "operationTime",
    "ok",
    "serverInfo",
    "serverParameters",
];

/// What running the winning plan cost. Each count is `None` when the server did not give a
/// plausible one.
#[derive(Debug, Clone, Default, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct ExplainSummary {
    /// Documents returned (`nReturned`).
    pub returned: Option<u64>,
    /// `totalDocsExamined`.
    pub docs_examined: Option<u64>,
    /// `totalKeysExamined`.
    pub keys_examined: Option<u64>,
    /// `executionTimeMillis`.
    pub millis: Option<u64>,
    /// The indexes the winning plan reads, in plan order, each once (`_id_` for an `_id`
    /// lookup). Empty: no index.
    pub indexes: Vec<String>,
    /// A stage reads the whole collection (`COLLSCAN`).
    pub collection_scan: bool,
    /// A stage sorts in memory (`SORT`): no index gives the order.
    pub in_memory_sort: bool,
    /// The reply had a winning plan this summary was read from (a find's reply, or the
    /// aggregate form a view or a time series gets: `stages[0].$cursor`). False: the
    /// indexes and flags above say nothing.
    pub summarised: bool,
}

/// One stage of the winning plan, in plan order (a stage before the stages it reads).
#[derive(Debug, Clone, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct PlanStage {
    /// How many stages this one is under (0: the plan's top stage).
    pub depth: u32,
    /// The server's name of the stage (`FETCH`, `IXSCAN`, `COLLSCAN`, `SORT`…).
    pub stage: String,
    /// The index it reads, if any.
    pub index: Option<String>,
}

/// The explain of a page.
#[derive(Debug, Clone, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct ExplainResult {
    pub summary: ExplainSummary,
    pub plan: Vec<PlanStage>,
    /// The plan has more than what is listed (stages, nodes, depth or index names).
    pub plan_cut: bool,
    /// A stage or index name was cut at [`MAX_TEXT_CHARS`].
    pub texts_cut: bool,
    /// The reply in relaxed Extended JSON, indented, without the bookkeeping fields;
    /// `None` when it is above [`MAX_RAW_BYTES`].
    pub raw_ejson: Option<String>,
    /// The JSON is cut, or missing because the reply is too large.
    pub raw_cut: bool,
    /// The BSON size of the reply shown (bookkeeping fields left out).
    pub reply_bytes: u64,
    /// The server stopped running the plan (`executionSuccess: false`), why: its time limit,
    /// or its message (one line, bounded). The counts are those reached until then.
    pub stopped: Option<String>,
}

fn millis(d: Duration) -> i64 {
    i64::try_from(d.as_millis()).unwrap_or(i64::MAX)
}

/// The `explain` of the `find` of `spec` on the collection `name`, at [`VERBOSITY`]. The
/// only command this module sends.
pub(crate) fn explain_command(name: &str, spec: &FindSpec) -> AppResult<Document> {
    let mut find = doc! { "find": name, "filter": spec.filter.clone() };
    if let Some(sort) = &spec.sort {
        find.insert("sort", sort.clone());
    }
    if let Some(projection) = &spec.projection {
        find.insert("projection", projection.clone());
    }
    if let Some(collation) = &spec.collation {
        let collation = mongodb::bson::to_document(collation)
            .map_err(|e| AppError::new(ErrorKind::Invalid, format!("collation: {e}")))?;
        find.insert("collation", collation);
    }
    if let Some(hint) = &spec.hint {
        let hint = match hint {
            Hint::Keys(keys) => Bson::Document(keys.clone()),
            Hint::Name(name) => Bson::String(name.clone()),
            _ => return Err(AppError::new(ErrorKind::Invalid, "hint: not supported")),
        };
        find.insert("hint", hint);
    }
    find.insert("skip", i64::try_from(spec.skip).unwrap_or(i64::MAX));
    if let Some(limit) = spec.limit {
        find.insert("limit", i64::try_from(limit).unwrap_or(i64::MAX));
    }
    let max_time = millis(spec.max_time);
    find.insert("maxTimeMS", max_time);
    // At the top level too: the server enforces it there, not inside the explained command.
    Ok(doc! { "explain": find, "verbosity": VERBOSITY, "maxTimeMS": max_time })
}

/// An error of an explain or an export as the interface shows it: control and format
/// characters (line breaks, bidirectional overrides, zero-width…) of the server's text
/// written as spaces, at most [`MAX_MESSAGE_CHARS`] characters. The driver puts no
/// connection string or credential in its errors (`map_error`).
pub(crate) fn clean_error(mut e: AppError) -> AppError {
    let shown: String = e
        .message
        .chars()
        .map(|c| {
            if crate::driver::ddl::fragment::is_control_or_format(c) {
                ' '
            } else {
                c
            }
        })
        .collect();
    e.message = cut_chars(shown.trim(), MAX_MESSAGE_CHARS).0;
    e
}

/// A stage or index name, cut (and `cut` set) past [`MAX_TEXT_CHARS`].
fn text(s: &str, cut: &mut bool) -> String {
    let (out, was_cut) = cut_chars(s, MAX_TEXT_CHARS);
    *cut |= was_cut;
    out
}

/// What the walk of a plan found.
#[derive(Default)]
struct Walk {
    summary: ExplainSummary,
    plan: Vec<PlanStage>,
    plan_cut: bool,
    texts_cut: bool,
}

impl Walk {
    fn index(&mut self, name: &str) {
        if self.summary.indexes.iter().any(|i| i == name) {
            return;
        }
        if self.summary.indexes.len() >= MAX_INDEXES {
            self.plan_cut = true;
            return;
        }
        let name = text(name, &mut self.texts_cut);
        // A cut name may now equal one already listed.
        if !self.summary.indexes.contains(&name) {
            self.summary.indexes.push(name);
        }
    }

    fn stage(&mut self, node: &Document, stage: &str, depth: u32) {
        match stage {
            "COLLSCAN" => self.summary.collection_scan = true,
            "SORT" => self.summary.in_memory_sort = true,
            // An `_id` lookup reads the `_id_` index without naming it.
            "IDHACK" | "EXPRESS_IDHACK" => self.index("_id_"),
            _ => {}
        }
        let index = match node.get("indexName") {
            Some(Bson::String(name)) => {
                self.index(name);
                Some(text(name, &mut self.texts_cut))
            }
            _ => None,
        };
        if self.plan.len() >= MAX_PLAN_STAGES {
            self.plan_cut = true;
            return;
        }
        let stage = text(stage, &mut self.texts_cut);
        self.plan.push(PlanStage {
            depth,
            stage,
            index,
        });
    }

    /// Walks the plan `root` in order without recursing: every document under it (a
    /// stage's `inputStage`, `inputStages`, a sharded plan's `shards`, 7.0's `queryPlan`…)
    /// that has a `stage` is one; the slot-based plan of the SBE engine is left out.
    fn plan(&mut self, root: &Document) {
        let mut stack: Vec<(&Document, u32, usize)> = vec![(root, 0, 1)];
        let mut nodes = 0_usize;
        while let Some((node, depth, nesting)) = stack.pop() {
            nodes += 1;
            if nodes > MAX_PLAN_NODES {
                self.plan_cut = true;
                break;
            }
            let mut under = depth;
            if let Some(Bson::String(stage)) = node.get("stage") {
                self.stage(node, stage, depth);
                under = depth.saturating_add(1);
            }
            let mut children: Vec<&Document> = Vec::new();
            for (key, value) in node {
                if key == "slotBasedPlan" {
                    continue;
                }
                match value {
                    Bson::Document(d) => children.push(d),
                    Bson::Array(items) => children.extend(items.iter().filter_map(|v| match v {
                        Bson::Document(d) => Some(d),
                        _ => None,
                    })),
                    _ => {}
                }
            }
            if children.is_empty() {
                continue;
            }
            if nesting >= MAX_DOC_DEPTH {
                self.plan_cut = true;
                continue;
            }
            // Reversed: the first child is walked first.
            stack.extend(children.into_iter().rev().map(|d| (d, under, nesting + 1)));
        }
    }
}

/// Whether `doc` nests deeper than `max` levels, walked without recursion.
pub(crate) fn nested_deeper_than(doc: &Document, max: usize) -> bool {
    let mut stack: Vec<(&Bson, usize)> = doc.values().map(|v| (v, 1)).collect();
    while let Some((value, depth)) = stack.pop() {
        let children: Box<dyn Iterator<Item = &Bson>> = match value {
            Bson::Document(d) => Box::new(d.values()),
            Bson::Array(a) => Box::new(a.iter()),
            Bson::JavaScriptCodeWithScope(c) => Box::new(c.scope.values()),
            _ => continue,
        };
        if depth >= max {
            return true;
        }
        stack.extend(children.map(|v| (v, depth + 1)));
    }
    false
}

/// Where the reply keeps `field` (`queryPlanner`, `executionStats`): at the top for a find,
/// under `stages[0].$cursor` in the aggregate form the classic engine gives a view or a time
/// series.
fn part<'a>(reply: &'a Document, field: &str) -> Option<&'a Document> {
    reply.get_document(field).ok().or_else(|| {
        reply
            .get_array("stages")
            .ok()?
            .first()?
            .as_document()?
            .get_document("$cursor")
            .ok()?
            .get_document(field)
            .ok()
    })
}

/// The explain of `reply`, the server's answer to [`explain_command`] (nested at most
/// [`MAX_DOC_DEPTH`] levels: see [`nested_deeper_than`]).
pub(crate) fn read_reply(mut reply: Document) -> ExplainResult {
    let mut walk = Walk::default();
    let mut stopped = None;
    if let Some(stats) = part(&reply, "executionStats") {
        if matches!(stats.get("executionSuccess"), Some(Bson::Boolean(false))) {
            stopped = Some(match (stats.get("errorCode"), stats.get("errorMessage")) {
                (Some(Bson::Int32(MAX_TIME_MS_EXPIRED)), _) => {
                    "the server stopped the query at its time limit (maxTimeMS)".to_string()
                }
                (_, Some(Bson::String(m))) => {
                    clean_error(AppError::new(ErrorKind::Query, m.clone())).message
                }
                _ => "the server stopped the query".to_string(),
            });
        }
        walk.summary.returned = count_of(stats.get("nReturned"));
        walk.summary.docs_examined = count_of(stats.get("totalDocsExamined"));
        walk.summary.keys_examined = count_of(stats.get("totalKeysExamined"));
        walk.summary.millis = count_of(stats.get("executionTimeMillis"));
    }
    if let Some(plan) = part(&reply, "queryPlanner").and_then(|p| p.get_document("winningPlan").ok()) {
        walk.plan(plan);
        walk.summary.summarised = !walk.plan.is_empty();
    }
    for field in BOOKKEEPING {
        reply.remove(field);
    }
    // The size first: a reply too large is never turned into JSON.
    let reply_bytes = RawDocumentBuf::from_document(&reply)
        .map(|raw| raw.as_bytes().len())
        .unwrap_or(usize::MAX);
    let (raw_ejson, raw_cut) = if reply_bytes <= MAX_RAW_BYTES {
        let (json, cut) =
            relaxed_bounded(Bson::Document(reply), MAX_RAW_JSON_BYTES, Layout::Indented);
        (Some(json), cut)
    } else {
        (None, true)
    };
    ExplainResult {
        summary: walk.summary,
        plan: walk.plan,
        plan_cut: walk.plan_cut,
        texts_cut: walk.texts_cut,
        raw_ejson,
        raw_cut,
        reply_bytes: u64::try_from(reply_bytes).unwrap_or(u64::MAX),
        stopped,
    }
}

/// Runs the explain `command` on `db` on a thread of its own with an
/// [`EXPLAIN_STACK_BYTES`] stack (polled through the runtime's handle, so the driver's
/// connections are the session's): the driver's recursive decoding of the reply, the depth
/// check, the summary and the drop of the reply all happen there. Bounded by `max_time` plus
/// [`ANSWER_GRACE`]; a caller that stops waiting leaves it to that bound.
async fn explain_on_deep_stack(
    db: Database,
    command: Document,
    criteria: Option<SelectionCriteria>,
    max_time: Duration,
) -> AppResult<ExplainResult> {
    let handle = tokio::runtime::Handle::current();
    let (tx, rx) = tokio::sync::oneshot::channel();
    std::thread::Builder::new()
        .name("mongo-explain".into())
        .stack_size(EXPLAIN_STACK_BYTES)
        .spawn(move || {
            let answer = handle.block_on(async move {
                let mut run = db.run_command(command);
                if let Some(criteria) = criteria {
                    run = run.selection_criteria(criteria);
                }
                tokio::time::timeout(max_time + ANSWER_GRACE, async { run.await }).await
            });
            let result = match answer {
                Ok(Ok(reply)) if nested_deeper_than(&reply, MAX_DOC_DEPTH) => Err(AppError::new(
                    ErrorKind::Query,
                    format!("the server's explain is nested deeper than {MAX_DOC_DEPTH} levels"),
                )),
                Ok(Ok(reply)) => Ok(read_reply(reply)),
                Ok(Err(e)) => Err(read_error(&e, max_time)),
                Err(_) => Err(AppError::new(
                    ErrorKind::Query,
                    format!(
                        "the server did not answer within {} s",
                        (max_time + ANSWER_GRACE).as_secs()
                    ),
                )),
            };
            // The receiver is gone when the explain was cancelled meanwhile.
            let _ = tx.send(result);
        })
        .map_err(|e| AppError::new(ErrorKind::Io, format!("cannot run the explain: {e}")))?;
    rx.await
        .map_err(|_| AppError::new(ErrorKind::Io, "the explain stopped unexpectedly"))?
}

impl MongoSession {
    /// See `DocumentSession::explain` and the module's documentation.
    pub(super) async fn read_explain(
        &self,
        obj: &ObjectRef,
        q: &DocumentQuery,
        offset: u64,
        limit: u32,
    ) -> AppResult<ExplainResult> {
        let name = collection_name(obj)?.to_string();
        let c = compile(q).await?;
        let db = self.db_of(obj)?;
        self.run_read(obj, async {
            let Some((skip, n)) = window(&c, offset, limit)? else {
                return Err(AppError::new(
                    ErrorKind::Invalid,
                    "nothing to explain: this page is past the query's limit",
                ));
            };
            let by_id = self.plain_collection(&db, obj).await?;
            let spec = FindSpec::new(&c, by_id, skip, Some(u64::from(n)));
            let command = explain_command(&name, &spec)?;
            let criteria = self.client.selection_criteria().cloned();
            explain_on_deep_stack(db.clone(), command, criteria, c.max_time).await
        })
        .await
        .map_err(clean_error)
    }
}

#[cfg(test)]
pub(crate) mod tests {
    use mongodb::bson::{Decimal128, doc};

    use super::*;

    fn spec(q: DocumentQuery, by_id: bool, skip: u64, limit: Option<u64>) -> FindSpec {
        FindSpec::new(&q.compile().unwrap(), by_id, skip, limit)
    }

    #[test]
    fn sends_only_the_explain_of_the_find() {
        // The page's own find, with the page's skip and limit, explained.
        let full = DocumentQuery {
            filter: "{status: 'paid'}".into(),
            project: "{total: 1}".into(),
            sort: "{total: -1}".into(),
            collation: "{locale: 'fr'}".into(),
            hint: "{status: 1}".into(),
            skip: Some(5),
            limit: Some(100),
            max_time_ms: Some(2000),
        };
        let s = spec(full, true, 25, Some(10));
        let command = explain_command("orders", &s).unwrap();
        let collation = mongodb::bson::to_document(s.collation.as_ref().unwrap()).unwrap();
        assert_eq!(
            command,
            doc! {
                "explain": {
                    "find": "orders",
                    "filter": {"status": "paid"},
                    "sort": {"total": -1},
                    "projection": {"total": 1},
                    "collation": collation,
                    "hint": {"status": 1},
                    "skip": 25_i64,
                    "limit": 10_i64,
                    "maxTimeMS": 2000_i64,
                },
                "verbosity": "executionStats",
                "maxTimeMS": 2000_i64,
            }
        );
        // The same values as the page's find options.
        let o = s.find_options(11);
        assert_eq!(o.sort, Some(doc! {"total": -1}));
        assert_eq!(o.projection, Some(doc! {"total": 1}));
        assert_eq!(o.hint, Some(Hint::Keys(doc! {"status": 1})));
        assert_eq!(o.skip, Some(25));
        assert_eq!(o.limit, Some(10));
        assert_eq!(o.max_time, Some(Duration::from_millis(2000)));
        // No user sort: `_id` on a plain collection, natural order on a view; an index name.
        let plain = DocumentQuery {
            hint: "status_1".into(),
            ..Default::default()
        };
        let by_id = explain_command("c", &spec(plain.clone(), true, 0, Some(50))).unwrap();
        assert_eq!(
            by_id.get_document("explain").unwrap(),
            &doc! {"find": "c", "filter": {}, "sort": {"_id": 1}, "hint": "status_1",
            "skip": 0_i64, "limit": 50_i64, "maxTimeMS": 60_000_i64}
        );
        let view = explain_command("v", &spec(plain, false, 0, Some(50))).unwrap();
        assert!(!view.get_document("explain").unwrap().contains_key("sort"));
        // Operators that run code never reach a command: refused when the query compiles.
        for filter in ["{$where: 'true'}", "{a: {$function: {}}}"] {
            let q = DocumentQuery {
                filter: filter.into(),
                ..Default::default()
            };
            assert_eq!(q.compile().unwrap_err().kind, ErrorKind::Invalid);
        }

        // This file sends that command and nothing else: every method it calls is on this
        // list, so a new driver call (`.list_indexes(`, `.aggregate(`…) fails here first.
        let source = include_str!("explain.rs");
        let code = &source[..source.find("#[cfg(test)]").unwrap()];
        assert_eq!(code.matches(".run_command(").count(), 1);
        assert_eq!(code.matches("explain_command(&name, &spec)").count(), 1);
        let allowed: std::collections::BTreeSet<&str> = ALLOWED_METHODS.iter().copied().collect();
        let called = method_calls(code);
        assert_eq!(
            called.iter().map(String::as_str).collect::<std::collections::BTreeSet<_>>(),
            allowed,
            "methods called by explain.rs"
        );
    }

    /// Every `.name(` call of `code`.
    pub(crate) fn method_calls(code: &str) -> std::collections::BTreeSet<String> {
        let mut out = std::collections::BTreeSet::new();
        let bytes = code.as_bytes();
        for (i, _) in code.match_indices('.') {
            let name: String = code[i + 1..]
                .chars()
                .take_while(|c| c.is_ascii_alphanumeric() || *c == '_')
                .collect();
            let after = i + 1 + name.len();
            let generic = bytes.get(after) == Some(&b':');
            if !name.is_empty()
                && !name.starts_with(|c: char| c.is_ascii_digit())
                && (bytes.get(after) == Some(&b'(') || generic)
            {
                out.insert(name);
            }
        }
        out
    }

    /// Every method `explain.rs` calls. The driver's: `run_command` (once, the explain),
    /// `selection_criteria`; the session's `plain_collection` (a cached `listCollections`),
    /// `run_read`, `db_of`. The rest are std / bson accessors and builders.
    const ALLOWED_METHODS: &[&str] = &[
        "and_then",
        "any",
        "as_bytes",
        "as_document",
        "as_millis",
        "as_secs",
        "block_on",
        "chars",
        "clone",
        "cloned",
        "collect",
        "contains",
        "db_of",
        "extend",
        "filter_map",
        "first",
        "get",
        "get_array",
        "get_document",
        "index",
        "insert",
        "into",
        "into_iter",
        "is_empty",
        "iter",
        "len",
        "map",
        "map_err",
        "name",
        "ok",
        "or_else",
        "plain_collection",
        "plan",
        "pop",
        "push",
        "remove",
        "rev",
        "run_command",
        "run_read",
        "saturating_add",
        "selection_criteria",
        "send",
        "spawn",
        "stack_size",
        "stage",
        "to_string",
        "trim",
        "unwrap_or",
        "values",
    ];

    /// A 7.0 reply: the plan under `queryPlan`, the SBE plan beside it.
    fn reply_7(plan: Document, stats: Document) -> Document {
        doc! {
            "explainVersion": "2",
            "queryPlanner": {
                "namespace": "db.c",
                "winningPlan": {"queryPlan": plan, "slotBasedPlan": {"slots": "…", "stages": "[1] scan"}},
                "rejectedPlans": [{"queryPlan": {"stage": "COLLSCAN"}}],
            },
            "executionStats": stats,
            "command": {"find": "c", "filter": {"a": 5}},
            "serverInfo": {"host": "h", "version": "7.0.0"},
            "serverParameters": {"internalQueryFacetBufferSizeBytes": 1},
            "ok": 1.0,
            "$clusterTime": {"clusterTime": 1},
            "operationTime": 1,
        }
    }

    fn stats(n: i32, docs: i64, keys: f64, ms: i32) -> Document {
        doc! {"nReturned": n, "totalDocsExamined": docs, "totalKeysExamined": keys, "executionTimeMillis": ms}
    }

    #[test]
    fn index_scan_fetch_and_limit() {
        let r = read_reply(reply_7(
            doc! {"stage": "LIMIT", "inputStage": {"stage": "FETCH", "inputStage":
            {"stage": "IXSCAN", "indexName": "a_1", "keyPattern": {"a": 1}}}},
            stats(3, 3, 3.0, 0),
        ));
        assert_eq!(
            r.summary,
            ExplainSummary {
                returned: Some(3),
                docs_examined: Some(3),
                keys_examined: Some(3),
                millis: Some(0),
                indexes: vec!["a_1".into()],
                collection_scan: false,
                in_memory_sort: false,
                summarised: true,
            }
        );
        let stages: Vec<(u32, &str, Option<&str>)> = r
            .plan
            .iter()
            .map(|s| (s.depth, s.stage.as_str(), s.index.as_deref()))
            .collect();
        assert_eq!(
            stages,
            [
                (0, "LIMIT", None),
                (1, "FETCH", None),
                (2, "IXSCAN", Some("a_1"))
            ]
        );
        // The rejected plans are not the plan; the bookkeeping is not shown.
        let raw = r.raw_ejson.unwrap();
        assert!(!r.raw_cut);
        for gone in [
            "serverInfo",
            "serverParameters",
            "$clusterTime",
            "operationTime",
            "\"ok\"",
        ] {
            assert!(!raw.contains(gone), "{gone}");
        }
        assert!(raw.contains("\"command\""));
        assert!(raw.contains("executionStats"));
    }

    #[test]
    fn collection_scan_and_in_memory_sort_are_flagged() {
        let r = read_reply(reply_7(
            doc! {"stage": "SORT", "sortPattern": {"b": 1}, "inputStage": {"stage": "COLLSCAN", "direction": "forward"}},
            stats(10, 200_000, 0.0, 120),
        ));
        assert!(r.summary.collection_scan);
        assert!(r.summary.in_memory_sort);
        assert!(r.summary.indexes.is_empty());
        assert_eq!(r.summary.docs_examined, Some(200_000));
        // An `_id` lookup, a merge of sorted index scans: no in-memory sort, two indexes.
        let r = read_reply(reply_7(
            doc! {"stage": "SORT_MERGE", "inputStages": [
                {"stage": "IXSCAN", "indexName": "b_1"},
                {"stage": "IDHACK"},
                {"stage": "IXSCAN", "indexName": "b_1"},
            ]},
            stats(1, 1, 1.0, 0),
        ));
        assert!(!r.summary.in_memory_sort);
        assert!(!r.summary.collection_scan);
        assert_eq!(r.summary.indexes, ["b_1", "_id_"]);
    }

    #[test]
    fn sharded_plans_list_every_shard() {
        let reply = doc! {
            "queryPlanner": {"winningPlan": {"stage": "SHARD_MERGE", "shards": [
                {"shardName": "s0", "winningPlan": {"stage": "FETCH", "inputStage": {"stage": "IXSCAN", "indexName": "x_1"}}},
                {"shardName": "s1", "winningPlan": {"queryPlan": {"stage": "COLLSCAN"}}},
            ]}},
            "executionStats": stats(4, 9, 2.0, 1),
        };
        let r = read_reply(reply);
        assert!(r.summary.collection_scan);
        assert_eq!(r.summary.indexes, ["x_1"]);
        let stages: Vec<(u32, &str)> = r.plan.iter().map(|s| (s.depth, s.stage.as_str())).collect();
        assert_eq!(
            stages,
            [
                (0, "SHARD_MERGE"),
                (1, "FETCH"),
                (2, "IXSCAN"),
                (1, "COLLSCAN")
            ]
        );
    }

    #[test]
    fn odd_numbers_are_none_not_a_panic() {
        for bad in [
            Bson::Int32(-1),
            Bson::Int64(-5),
            Bson::Double(f64::NAN),
            Bson::Double(f64::INFINITY),
            Bson::Double(-2.0),
            Bson::Int64(1 << 53),
            Bson::Double(1e300),
            Bson::String("12".into()),
            Bson::Decimal128(Decimal128::from_bytes([0; 16])),
            Bson::Null,
        ] {
            let reply = doc! {"executionStats": {"nReturned": bad.clone(), "totalDocsExamined": bad.clone(),
            "totalKeysExamined": bad.clone(), "executionTimeMillis": bad.clone()}};
            let s = read_reply(reply).summary;
            assert_eq!(
                (s.returned, s.docs_examined, s.keys_examined, s.millis),
                (None, None, None, None),
                "{bad:?}"
            );
        }
        // Not documents where documents are expected: nothing, no panic.
        let r = read_reply(doc! {"queryPlanner": 1, "executionStats": "x"});
        assert_eq!(r.summary, ExplainSummary::default());
        assert!(r.plan.is_empty());
        let r = read_reply(
            doc! {"queryPlanner": {"winningPlan": {"stage": 5, "inputStage": [1, "a"]}}},
        );
        assert!(r.plan.is_empty());
    }

    #[test]
    fn large_plans_and_texts_are_bounded() {
        // Building and dropping a deep document recurses: on a deep stack, as `read_reply`
        // runs (`deep`).
        std::thread::Builder::new()
            .stack_size(64 * 1024 * 1024)
            .spawn(large_plans_and_texts)
            .unwrap()
            .join()
            .unwrap();
    }

    fn large_plans_and_texts() {
        // A long chain of stages, deeper than the walk goes.
        let mut plan = doc! {"stage": "COLLSCAN"};
        for i in 0..(MAX_DOC_DEPTH + 50) {
            plan = doc! {"stage": format!("S{i}"), "inputStage": plan};
        }
        let r = read_reply(doc! {"queryPlanner": {"winningPlan": plan}});
        assert!(r.plan_cut);
        assert_eq!(r.plan.len(), MAX_PLAN_STAGES);
        // The scan under the cut is not seen: the flag says the plan is incomplete.
        assert!(!r.summary.collection_scan);

        // Many index names, and a very long one.
        let long = "i".repeat(MAX_TEXT_CHARS + 10);
        let mut inputs: Vec<Bson> = (0..40)
            .map(|i| Bson::Document(doc! {"stage": "IXSCAN", "indexName": format!("ix{i}")}))
            .collect();
        inputs.insert(
            0,
            Bson::Document(doc! {"stage": "IXSCAN", "indexName": long.as_str()}),
        );
        let r = read_reply(
            doc! {"queryPlanner": {"winningPlan": {"stage": "OR", "inputStages": inputs}}},
        );
        assert_eq!(r.summary.indexes.len(), MAX_INDEXES);
        assert!(r.texts_cut);
        assert!(r.plan_cut);
        assert_eq!(r.summary.indexes[0].chars().count(), MAX_TEXT_CHARS + 1);
        assert!(r.summary.indexes[0].ends_with('…'));

        // A reply too large for its JSON: the summary, no JSON.
        let big = "x".repeat(MAX_RAW_BYTES);
        let r = read_reply(doc! {
            "queryPlanner": {"winningPlan": {"stage": "COLLSCAN", "filter": {"a": big.as_str()}}},
            "executionStats": stats(1, 1, 0.0, 0),
        });
        assert!(r.summary.collection_scan);
        assert_eq!(r.raw_ejson, None);
        assert!(r.raw_cut);
        assert!(r.reply_bytes > MAX_RAW_BYTES as u64);
        // Large but allowed: the JSON is cut and flagged.
        let mid = "y".repeat(MAX_RAW_JSON_BYTES * 2);
        let r = read_reply(doc! {"command": {"filter": {"a": mid.as_str()}}});
        assert!(r.raw_cut);
        assert!(r.raw_ejson.unwrap().len() <= MAX_RAW_JSON_BYTES);
    }

    #[test]
    fn errors_are_one_bounded_line() {
        let e = clean_error(AppError::new(
            ErrorKind::Query,
            format!("bad \u{202E}value\nhere\u{200B}{}", "z".repeat(5000)),
        ));
        assert_eq!(e.kind, ErrorKind::Query);
        assert!(e.message.starts_with("bad  value here "), "{}", e.message);
        assert!(!e.message.contains(['\u{202E}', '\n', '\u{200B}']));
        assert_eq!(e.message.chars().count(), MAX_MESSAGE_CHARS + 1);
    }

    #[test]
    fn a_run_stopped_by_the_server_is_said() {
        let mut timed = stats(0, 870, 0.0, 36);
        timed.insert("executionSuccess", false);
        timed.insert("errorCode", 50);
        timed.insert("errorMessage", "operation exceeded time limit");
        let r = read_reply(reply_7(doc! {"stage": "COLLSCAN"}, timed));
        assert_eq!(r.stopped.as_deref(), Some("the server stopped the query at its time limit (maxTimeMS)"));
        assert_eq!(r.summary.docs_examined, Some(870));
        let mut other = stats(0, 1, 0.0, 0);
        other.insert("executionSuccess", false);
        other.insert("errorMessage", "bad\n\u{202E}thing");
        let r = read_reply(reply_7(doc! {"stage": "COLLSCAN"}, other));
        assert_eq!(r.stopped.as_deref(), Some("bad  thing"));
        assert_eq!(read_reply(reply_7(doc! {"stage": "COLLSCAN"}, stats(1, 1, 0.0, 0))).stopped, None);
    }

    #[test]
    fn views_answer_in_the_aggregate_form() {
        // The classic engine's reply for a view: the find's parts under stages[0].$cursor.
        let reply = doc! {
            "explainVersion": "1",
            "stages": [
                {"$cursor": {
                    "queryPlanner": {"winningPlan": {"stage": "PROJECTION_SIMPLE", "inputStage": {"stage": "COLLSCAN"}}},
                    "executionStats": stats(2, 4, 0.0, 0),
                }},
                {"$match": {"status": "paid"}},
            ],
        };
        let r = read_reply(reply);
        assert!(r.summary.summarised);
        assert!(r.summary.collection_scan);
        assert_eq!(r.summary.returned, Some(2));
        assert_eq!(r.summary.docs_examined, Some(4));
        // A reply this reader does not know: said, not shown as "no index".
        for reply in [
            doc! {"stages": [{"$cursor": {"queryPlanner": {"namespace": "db.v"}}}]},
            doc! {"queryPlanner": {"winningPlan": {"queryPlan": "opaque"}}},
            doc! {"shards": {"s0": {"queryPlanner": {}}}},
        ] {
            let r = read_reply(reply);
            assert!(!r.summary.summarised, "{:?}", r.summary);
            assert!(r.summary.indexes.is_empty());
        }
    }

    /// `{a: {a: … {}}}` with `levels` documents inside one another, written as bytes (no
    /// recursion to build it).
    fn nested_raw(levels: usize) -> RawDocumentBuf {
        let mut bytes = Vec::with_capacity(5 + 8 * levels);
        for i in (1..levels).rev() {
            bytes.extend_from_slice(&((5 + 8 * i) as i32).to_le_bytes());
            bytes.extend_from_slice(&[0x03, b'a', 0]);
        }
        bytes.extend_from_slice(&[5, 0, 0, 0, 0]);
        bytes.extend(std::iter::repeat_n(0_u8, levels - 1));
        RawDocumentBuf::from_bytes(bytes).unwrap()
    }

    /// The driver decodes a reply recursively (mongodb 3.9 has no raw `run_command`), at most
    /// `bson::nesting::MAX_NESTING` levels (#619): a million levels fail to decode, on any
    /// stack; a reply as deep as that limit decodes on the explain's own stack and is refused
    /// by the walk that does not recurse.
    #[test]
    fn deep_replies_are_refused_without_recursing() {
        let too_deep = Document::try_from(nested_raw(1_000_000).as_ref()).unwrap_err();
        assert!(
            too_deep
                .to_string()
                .contains(mongodb::bson::nesting::NESTING_ERROR),
            "{too_deep}"
        );
        let raw = nested_raw(mongodb::bson::nesting::MAX_NESTING);
        let refused = std::thread::Builder::new()
            .stack_size(EXPLAIN_STACK_BYTES)
            .spawn(move || {
                let decoded = Document::try_from(raw.as_ref()).unwrap();
                nested_deeper_than(&decoded, MAX_DOC_DEPTH)
            })
            .unwrap()
            .join()
            .unwrap();
        assert!(refused);
        let mut ok = doc! {"a": 1};
        for _ in 0..(MAX_DOC_DEPTH - 2) {
            ok = doc! {"a": ok};
        }
        assert!(!nested_deeper_than(&ok, MAX_DOC_DEPTH));
        assert!(nested_deeper_than(&doc! {"a": [[[1]]]}, 3));
        assert!(!nested_deeper_than(&doc! {"a": [[1]]}, 3));
    }

    #[test]
    fn explain_wire_names() {
        let r = ExplainResult {
            summary: ExplainSummary {
                returned: Some(1),
                docs_examined: Some(2),
                keys_examined: None,
                millis: Some(3),
                indexes: vec!["a_1".into()],
                collection_scan: false,
                in_memory_sort: true,
                summarised: true,
            },
            plan: vec![PlanStage {
                depth: 0,
                stage: "IXSCAN".into(),
                index: Some("a_1".into()),
            }],
            plan_cut: false,
            texts_cut: false,
            raw_ejson: Some("{}".into()),
            raw_cut: false,
            reply_bytes: 5,
            stopped: None,
        };
        // Mirrored by the ExplainResult fixture of src/lib/types.shape.test.ts.
        assert_eq!(
            serde_json::to_value(r).unwrap(),
            serde_json::json!({
                "summary": {"returned": 1, "docsExamined": 2, "keysExamined": null, "millis": 3,
                    "indexes": ["a_1"], "collectionScan": false, "inMemorySort": true, "summarised": true},
                "plan": [{"depth": 0, "stage": "IXSCAN", "index": "a_1"}],
                "planCut": false, "textsCut": false, "rawEjson": "{}", "rawCut": false, "replyBytes": 5, "stopped": null,
            })
        );
    }
}
