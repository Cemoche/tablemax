//! Table metadata shared by every driver (`Session::table_info`): columns, keys, indexes,
//! foreign keys, and the row key that decides whether the grid may edit the table.

use std::cmp::Ordering;

use serde::{Deserialize, Serialize};

use super::{ObjectKind, ObjectRef};
use crate::error::{AppError, ErrorKind};

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ColumnInfo {
    pub name: String,
    /// PostgreSQL: `format_type` (`character varying(20)[]`, `timestamp with time zone`,
    /// an enum or domain off the search path schema-qualified); MySQL/MariaDB:
    /// `COLUMN_TYPE` in MySQL 8.0.19+'s form on both (`int(11)` → `int`, `year(4)` →
    /// `year`; a signed `tinyint(1)` and ZEROFILL widths kept, see `mysql::integer_type`);
    /// SQLite: the declared type.
    pub type_name: String,
    /// The type without its modifier, for casting a value compared with or written to the
    /// column (a cast to `varchar(5)` / `numeric(12,2)` would truncate or round it first;
    /// the column itself enforces the modifier on write). PostgreSQL:
    /// `format_type(atttypid, -1)`, which names the type itself (`bpchar`, `"bit"`,
    /// `bpchar[]`): with NULL it prints `character` / `bit`, which parse back as `char(1)`
    /// / `bit(1)` and would cut the value. A domain resolves (recursively, domain over
    /// domain) to its underlying base type, also with `-1`: a cast to the domain itself
    /// applies the domain's modifier and would cut too; writing to the column still
    /// enforces the domain's modifier and CHECKs. MySQL/MariaDB and SQLite: same as
    /// `type_name`.
    pub base_type: String,
    pub nullable: bool,
    /// The default as an SQL expression (string literals quoted, e.g. `'abc'`, `0`,
    /// `CURRENT_TIMESTAMP`); `None` without a default or with `DEFAULT NULL`.
    pub default: Option<String>,
    /// serial / identity / AUTO_INCREMENT / SQLite `INTEGER PRIMARY KEY` (rowid alias).
    pub auto_increment: bool,
    /// Generated (computed) column: never editable.
    pub generated: bool,
    /// Holds bytes, which the grid shows as a preview and cannot edit as text: PostgreSQL
    /// `bytea` (and domains over it), MySQL/MariaDB binary/varbinary/blob/bit/geometry
    /// types, SQLite columns whose declared type contains BLOB.
    #[serde(default)]
    pub binary: bool,
    pub comment: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct IndexInfo {
    pub name: String,
    /// Key columns in index order; an expression part is shown as its expression
    /// (PostgreSQL, MySQL) or `(expression)` (SQLite).
    pub columns: Vec<String>,
    pub unique: bool,
    pub primary: bool,
    /// `CREATE INDEX ...` when the engine has one: PostgreSQL (`pg_get_indexdef`), SQLite
    /// named indexes, MySQL/MariaDB (written from `information_schema.STATISTICS`, the
    /// primary key as `ALTER TABLE … ADD PRIMARY KEY`; with the method and `INVISIBLE` /
    /// `IGNORED`, without the index COMMENT or a FULLTEXT `WITH PARSER`, which the catalog
    /// does not give: the server's own DDL shows them).
    pub definition: Option<String>,
    /// What needs the index, so that `DROP INDEX` alone refuses it (the Index view and
    /// `ddl::validate` refuse to drop it); `None`: nothing does, or the engine does not say.
    /// PostgreSQL (issue #639): what the catalog says. MySQL / MariaDB and SQLite (issue
    /// #668): only `ForeignKey`, for the one index of the table that can serve a foreign key
    /// ([`mark_fk_owners`]); their primary key is `primary`, SQLite's
    /// `sqlite_autoindex_…` is known by its name.
    #[serde(default)]
    pub owner: Option<IndexOwner>,
}

/// What needs an index (PostgreSQL), as the server says when `DROP INDEX` refuses it.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct IndexOwner {
    pub kind: IndexOwnerKind,
    /// The constraint's name, or the parent index's (`ParentIndex`).
    pub name: String,
    /// The table of the foreign key (`ForeignKey`) or of the parent index (`ParentIndex`);
    /// `None` for a constraint of the index's own table.
    pub table: Option<ObjectRef>,
}

impl IndexOwner {
    /// The index is dropped with its constraint (`ALTER TABLE … DROP CONSTRAINT`, never
    /// `CASCADE`): a `UNIQUE` or `EXCLUDE` constraint of the index's own table, which
    /// nothing else needs (a foreign key or a parent index would be the owner instead).
    pub fn drops_with_constraint(&self) -> bool {
        matches!(self.kind, IndexOwnerKind::Unique | IndexOwnerKind::Exclusion)
            && self.table.is_none()
    }
}

/// Why `DROP INDEX` refuses an index. One per index: a parent index first, then a foreign
/// key that references it (first by name, as declared), then the index's own constraint.
/// The structure editor drops the index of a `Unique` or `Exclusion` constraint as
/// `ALTER TABLE … DROP CONSTRAINT`; it refuses the others.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum IndexOwnerKind {
    /// The index of the table's primary key constraint (`pg_constraint.contype = 'p'`).
    PrimaryKey,
    /// The index of a `UNIQUE` constraint of the table (`'u'`).
    Unique,
    /// The index of an `EXCLUDE` constraint of the table (`'x'`).
    Exclusion,
    /// A unique index a foreign key references (`'f'`, `conindid`), on any table: the
    /// server refuses because the constraint depends on it. MySQL / MariaDB and SQLite
    /// (issue #668): the only index of the table that can serve a foreign key, on its
    /// referencing or its referenced side ([`mark_fk_owners`]).
    ForeignKey,
    /// A partition's index attached to an index of the partitioned table (`pg_inherits`),
    /// its primary key's or unique constraint's included: only the parent can be dropped.
    ParentIndex,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ForeignKeyInfo {
    pub name: String,
    pub columns: Vec<String>,
    pub ref_schema: Option<String>,
    pub ref_table: String,
    pub ref_columns: Vec<String>,
    /// `NO ACTION`, `RESTRICT`, `CASCADE`, `SET NULL` or `SET DEFAULT`, as the server reports,
    /// except MySQL/MariaDB `RESTRICT`, read `NO ACTION` (one immediate check in InnoDB,
    /// synonyms in MariaDB, whose default reads `RESTRICT`) but on a MySQL NDB table, where
    /// `NO ACTION` is a deferred check.
    pub on_update: String,
    pub on_delete: String,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct TableInfo {
    pub object: ObjectRef,
    pub kind: ObjectKind,
    pub columns: Vec<ColumnInfo>,
    pub primary_key: Vec<String>,
    /// Primary index first, then by name.
    pub indexes: Vec<IndexInfo>,
    pub foreign_keys: Vec<ForeignKeyInfo>,
    /// Columns identifying one row: the primary key, else the first (by name) unique
    /// index whose columns are all NOT NULL, else `None`. Never a partial index (unique on
    /// a subset of the rows), an index with an expression part, or an invalid one.
    pub row_key: Option<Vec<String>>,
    /// SQLite: a table with a rowid (not `WITHOUT ROWID`, not a view). Always false elsewhere.
    pub has_rowid: bool,
    /// Columns that order a page of a table without a row key (`query::build_page`): the
    /// first plain columns of a ClickHouse sorting key (reading in that order is cheap and
    /// keeps OFFSET paging stable up to ties). Empty on every other engine. Backend only:
    /// not sent to the frontend, so the wire does not change.
    #[serde(skip)]
    pub order_key: Vec<String>,
    /// What tells this table from another one created later under the same name (#791),
    /// read with the rest of the metadata: a table tab binds it to its pending row changes,
    /// and the commit reads it again inside its transaction (`Session::apply_guarded`) and
    /// writes nothing when it differs. PostgreSQL: `pg_class.oid` and the column list
    /// (#945); MySQL / MariaDB: `CREATE_TIME` and the column list; SQLite: the schema cookie of the table's database;
    /// ClickHouse (read only in the grid: nothing commits on it yet): the table's UUID and
    /// its column list (`clickhouse::meta::identity_of`)
    /// (see each driver's `identity` for what it does not see), after the server identity of
    /// the session that read it (`dml::bind_server`, #790). `None` on engines whose grid has
    /// no commit and no identity.
    #[serde(default)]
    pub identity: Option<String>,
}

impl TableInfo {
    /// The grid may edit rows: a table with a row key.
    pub fn editable(&self) -> bool {
        self.kind == ObjectKind::Table && self.row_key.is_some()
    }

    pub fn column(&self, name: &str) -> Option<&ColumnInfo> {
        self.columns.iter().find(|c| c.name == name)
    }
}

/// The row key (see [`TableInfo::row_key`]). `candidates` are the unique indexes that may
/// serve as a key: drivers leave out partial indexes, which are only unique on a subset,
/// and indexes with an expression part, whose text could match a column named like it.
pub fn derive_row_key<'a>(
    primary_key: &[String],
    candidates: impl IntoIterator<Item = &'a IndexInfo>,
    columns: &[ColumnInfo],
) -> Option<Vec<String>> {
    if !primary_key.is_empty() {
        return Some(primary_key.to_vec());
    }
    let not_null = |name: &String| columns.iter().any(|c| &c.name == name && !c.nullable);
    let mut usable: Vec<&IndexInfo> = candidates
        .into_iter()
        .filter(|i| i.unique && !i.columns.is_empty() && i.columns.iter().all(not_null))
        .collect();
    usable.sort_by(|a, b| a.name.cmp(&b.name));
    usable.first().map(|i| i.columns.clone())
}

/// `NotFound` for a table or view that does not exist in `schema`.
pub fn object_not_found(schema: &str, name: &str) -> AppError {
    AppError::new(ErrorKind::NotFound, format!("{schema}.{name} not found"))
}

/// `None` for a missing default and for a NULL one (`NULL`, PostgreSQL `NULL::type`).
pub fn non_null_default(default: Option<String>) -> Option<String> {
    default.filter(|d| {
        let d = d.trim().to_ascii_lowercase();
        d != "null" && !d.starts_with("null::")
    })
}

/// The order of [`TableInfo::indexes`]: primary index first, then by name.
pub fn index_order(a: &IndexInfo, b: &IndexInfo) -> Ordering {
    b.primary.cmp(&a.primary).then_with(|| a.name.cmp(&b.name))
}

/// Primary index first, then by name ([`index_order`]).
pub fn sort_indexes(indexes: &mut [IndexInfo]) {
    indexes.sort_by(index_order);
}

/// A foreign key that needs an index on the table being read (issue #668): the table's own
/// key (its referencing columns) or a key of any table, this one included, that references
/// it (the referenced columns).
#[derive(Debug, Clone, PartialEq)]
pub struct FkNeed {
    /// The constraint's name.
    pub constraint: String,
    /// The table of the foreign key; `None` for a key of the table being read.
    pub table: Option<ObjectRef>,
    /// The columns of the table being read that the key needs an index on, in key order.
    pub columns: Vec<String>,
    /// The key references the table being read (`columns` are its referenced columns);
    /// false: the table's own key, on its referencing columns. A self-reference is both.
    pub referenced: bool,
}

/// Fills [`IndexInfo::owner`] (`ForeignKey`) of the index a foreign key needs when it is the
/// only index of the table that can serve that key (`serves(index, need)`, the engine's
/// rule): the server then refuses to drop it (MySQL / MariaDB) or the key stops working
/// (SQLite). When two indexes can serve a key, dropping either leaves the other: neither is
/// marked, the server decides (and a drop of both is refused by the server, reported as it
/// says). Keys are taken by name, then table, then side, so that two reads give the same owner; the
/// primary index (refused as such) and an index already owned are left as they are.
/// `serves` must err on the side of "can serve": a false "can" only lets the server refuse,
/// a false "cannot" refuses a drop the server would take.
pub fn mark_fk_owners(
    indexes: &mut [IndexInfo],
    mut needs: Vec<FkNeed>,
    serves: impl Fn(&IndexInfo, &FkNeed) -> bool,
) {
    let key = |n: &FkNeed| {
        (
            n.constraint.clone(),
            n.table.as_ref().map(|t| (t.schema.clone(), t.name.clone())),
            n.referenced,
        )
    };
    needs.sort_by_key(key);
    for need in needs {
        if need.columns.is_empty() {
            continue;
        }
        let mut able = indexes
            .iter()
            .enumerate()
            .filter(|(_, i)| serves(i, &need))
            .map(|(n, _)| n);
        let (Some(only), None) = (able.next(), able.next()) else {
            continue;
        };
        let index = &mut indexes[only];
        if index.primary || index.owner.is_some() {
            continue;
        }
        index.owner = Some(IndexOwner {
            kind: IndexOwnerKind::ForeignKey,
            name: need.constraint,
            table: need.table,
        });
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn column(name: &str, nullable: bool) -> ColumnInfo {
        ColumnInfo {
            name: name.into(),
            type_name: "int".into(),
            base_type: "int".into(),
            nullable,
            default: None,
            auto_increment: false,
            generated: false,
            binary: false,
            comment: None,
        }
    }

    fn index(name: &str, columns: &[&str], unique: bool) -> IndexInfo {
        IndexInfo {
            name: name.into(),
            columns: columns.iter().map(|c| c.to_string()).collect(),
            unique,
            primary: false,
            definition: None,
            owner: None,
        }
    }

    fn strings(v: &[&str]) -> Vec<String> {
        v.iter().map(|s| s.to_string()).collect()
    }

    /// Issue #668: the only index that can serve a key is marked; two that can, neither;
    /// keys taken by name whatever their order; primary and owned indexes kept as they are.
    #[test]
    fn fk_owner_is_the_only_index_that_can_serve() {
        let need = |c: &str, table: Option<&str>, cols: &[&str]| FkNeed {
            constraint: c.into(),
            table: table.map(|t| ObjectRef {
                schema: Some("s".into()),
                name: t.into(),
            }),
            columns: strings(cols),
            referenced: table.is_some(),
        };
        let pk = IndexInfo {
            primary: true,
            ..index("PRIMARY", &["id"], true)
        };
        let owned = IndexInfo {
            owner: Some(IndexOwner {
                kind: IndexOwnerKind::Unique,
                name: "u".into(),
                table: None,
            }),
            ..index("owned", &["o"], true)
        };
        let mut indexes = vec![
            pk,
            index("ia", &["a"], false),
            index("ib1", &["b"], false),
            index("ib2", &["b", "c"], false),
            index("ic", &["c"], false),
            owned.clone(),
            index("plain", &["p"], false),
        ];
        // Leading columns, in order (a MySQL-like rule).
        let serves = |i: &IndexInfo, n: &FkNeed| i.columns.starts_with(&n.columns);
        mark_fk_owners(
            &mut indexes,
            vec![
                need("z_fk", Some("child"), &["c"]),
                need("a_fk", Some("child"), &["c"]),
                need("self_fk", None, &["a"]),
                need("b_fk", None, &["b"]),
                need("id_fk", Some("child"), &["id"]),
                need("o_fk", Some("child"), &["o"]),
                need("none_fk", None, &["x"]),
                need("empty_fk", None, &[]),
            ],
            serves,
        );
        let owner = |n: &str| indexes.iter().find(|i| i.name == n).unwrap().owner.clone();
        assert_eq!(
            owner("ia"),
            Some(IndexOwner {
                kind: IndexOwnerKind::ForeignKey,
                name: "self_fk".into(),
                table: None
            })
        );
        assert_eq!(
            owner("ic").map(|o| (o.name, o.table)),
            Some((
                "a_fk".into(),
                Some(ObjectRef {
                    schema: Some("s".into()),
                    name: "child".into()
                })
            ))
        );
        for n in ["PRIMARY", "ib1", "ib2", "plain"] {
            assert_eq!(owner(n), None, "{n}");
        }
        assert_eq!(owner("owned"), owned.owner);
    }

    #[test]
    fn row_key_prefers_primary_then_first_not_null_unique_by_name() {
        let cols = [column("a", false), column("b", true), column("c", false)];
        let idx = [
            index("z_c", &["c"], true),
            index("a_b", &["b"], true),      // nullable column
            index("m_plain", &["a"], false), // not unique
            index("n_expr", &["lower(a)"], true),
            index("y_ac", &["a", "c"], true),
        ];
        assert_eq!(
            derive_row_key(&strings(&["b"]), &idx, &cols),
            Some(strings(&["b"]))
        );
        assert_eq!(derive_row_key(&[], &idx, &cols), Some(strings(&["a", "c"])));
        assert_eq!(derive_row_key(&[], &idx[..4], &cols), Some(strings(&["c"])));
        assert_eq!(derive_row_key(&[], &idx[1..4], &cols), None);
        assert_eq!(derive_row_key(&[], [], &cols), None);
    }

    #[test]
    fn editable_needs_a_table_with_a_row_key() {
        let mut info = TableInfo {
            object: ObjectRef {
                schema: None,
                name: "t".into(),
            },
            kind: ObjectKind::Table,
            columns: vec![column("a", false)],
            primary_key: vec![],
            indexes: vec![],
            foreign_keys: vec![],
            row_key: Some(strings(&["a"])),
            has_rowid: false,
            identity: None,
            order_key: Vec::new(),
        };
        assert!(info.editable());
        assert_eq!(info.column("a").map(|c| c.name.as_str()), Some("a"));
        assert!(info.column("zz").is_none());
        info.kind = ObjectKind::View;
        assert!(!info.editable());
        info.kind = ObjectKind::Table;
        info.row_key = None;
        assert!(!info.editable());
    }

    #[test]
    fn serializes_camel_case() {
        let c = ColumnInfo {
            auto_increment: true,
            ..column("id", false)
        };
        let v = serde_json::to_value(&c).unwrap();
        assert_eq!(v["typeName"], "int");
        assert_eq!(v["autoIncrement"], true);
        let fk = ForeignKeyInfo {
            name: "f".into(),
            columns: strings(&["a"]),
            ref_schema: None,
            ref_table: "p".into(),
            ref_columns: strings(&["id"]),
            on_update: "NO ACTION".into(),
            on_delete: "CASCADE".into(),
        };
        let v = serde_json::to_value(&fk).unwrap();
        assert_eq!(v["refTable"], "p");
        assert_eq!(v["onDelete"], "CASCADE");
    }

    /// The shape `src/lib/types.shape.test.ts` reads (issue #639).
    #[test]
    fn index_owner_serializes_camel_case() {
        let mut i = index("order_no_uidx", &["no"], true);
        assert_eq!(serde_json::to_value(&i).unwrap()["owner"], serde_json::Value::Null);
        i.owner = Some(IndexOwner {
            kind: IndexOwnerKind::ForeignKey,
            name: "line_no_fkey".into(),
            table: Some(ObjectRef {
                schema: Some("sales".into()),
                name: "line".into(),
            }),
        });
        assert_eq!(
            serde_json::to_value(&i).unwrap()["owner"],
            serde_json::json!({"kind": "foreignKey", "name": "line_no_fkey",
                "table": {"schema": "sales", "name": "line"}})
        );
        let kinds = [
            IndexOwnerKind::PrimaryKey,
            IndexOwnerKind::Unique,
            IndexOwnerKind::Exclusion,
            IndexOwnerKind::ParentIndex,
        ]
        .map(|k| serde_json::to_value(k).unwrap());
        assert_eq!(
            kinds,
            ["primaryKey", "unique", "exclusion", "parentIndex"].map(serde_json::Value::from)
        );
        // An info without the field (older cache, other engine) reads as no owner.
        let back: IndexInfo = serde_json::from_value(serde_json::json!({"name": "i",
            "columns": [], "unique": false, "primary": false, "definition": null}))
        .unwrap();
        assert_eq!(back.owner, None);
    }

    #[test]
    fn null_defaults_are_none() {
        for d in ["NULL", "null", " NULL::character varying"] {
            assert_eq!(non_null_default(Some(d.into())), None, "{d}");
        }
        assert_eq!(non_null_default(None), None);
        assert_eq!(
            non_null_default(Some("'NULL'".into())),
            Some("'NULL'".into())
        );
        assert_eq!(non_null_default(Some("0".into())), Some("0".into()));
    }

    #[test]
    fn primary_index_sorts_first() {
        let mut v = vec![index("b", &["x"], true), index("a", &["y"], false), {
            let mut p = index("z_pkey", &["id"], true);
            p.primary = true;
            p
        }];
        sort_indexes(&mut v);
        let names: Vec<_> = v.iter().map(|i| i.name.as_str()).collect();
        assert_eq!(names, ["z_pkey", "a", "b"]);
    }
}
