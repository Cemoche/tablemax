# MongoDB step 1 « Lecture » — manual check (for a human)

Plan: `docs/superpowers/plans/2026-10-19-tablemax-mongodb-01-read.md` (Task 12). MongoDB is
in the default build since #76: run this on a build started **without**
`TABLEMAX_EXPERIMENTAL` (or with it naming other engines only).

**Nothing in this file has been checked on a real window yet.** Tick the boxes as you go,
note what you saw, and attach a screenshot where a line says so. The column "Automated"
names the tests that already cover the backend side of a line (they run in CI against the
`mongo7` test server, without the flag since #76); what they cannot show is the window
itself: what is drawn, focus, keys, dialogs.

## Setup

```bash
bash scripts/test-dbs.sh up     # mongo7 on 127.0.0.1:27117 (TLS optional) + the test sshd on 2222
pnpm tauri dev                  # once, then close the window (creates app.db)
pnpm demo:db                    # seeds the MongoDB base "shop" and adds "Demo · MongoDB"
pnpm tauri dev
```

Check the seed first: `docker exec tablemax-test-mongo7-1 mongosh --quiet -u root -p tablemax
--authenticationDatabase admin shop --eval 'db.getCollectionInfos().map(c => c.name + ":" + c.type)'`
lists `customers:collection`, `orders:collection` and `paid_orders:view`.

- [ ] The seed ran and lists 2 collections and 1 view (not run by the PR that wrote it: no
      Docker access there).

## 1. Default build: MongoDB is there

| | Step | Expected | Automated |
|---|---|---|---|
| [ ] | `Ctrl+N`, open the Driver list | MongoDB is listed after SQLite (with no experimental engine on); the form still opens on PostgreSQL | `mongo_visible_without_flag` (App, ConnectionForm, WorkspaceView tests); Rust `mongo_connects_without_flag`, `mongo_is_saved_and_tested_without_any_flag` |
| [ ] | **Import from URL…**, paste `mongodb://app@db.example.com/shop` | Accepted, the form switches to MongoDB | `UrlImportDialog.test.tsx`, `connectionUrl.test.ts` |
| [ ] | Settings ▸ Keymap | No action is listed that the build cannot use (Redis console actions stay hidden) | `readmeShortcuts.test.ts`, `engine_offers` |

## 2. Direct connection

| | Step | Expected | Automated |
|---|---|---|---|
| [ ] | Connect **Demo · MongoDB**, password `tablemax` | Connects; the sidebar lists `customers`, `orders` and `paid_orders` | `connects_and_reports_version` |
| [ ] | Same with a wrong password | An authentication error that does not repeat the password | `wrong_password_is_auth_error`, `errors_never_carry_credentials` |
| [ ] | New connection, user `reader` / `tablemax`, database `tablemax_test`, Auth database `admin` | Connects; the database picker lists only what `reader` may read | `restricted_user_lists_authorized_databases` |
| [ ] | Type the URI `mongodb://root@127.0.0.1:27117/shop?authSource=admin&tls=false` in **URI** | Host, Port, User, Database, Auth database and TLS follow; editing a field rewrites the URI; **Copy URL** never holds the password | `uri_and_fields_stay_in_sync`, `password_never_in_output` |

## 3. TLS

The test server accepts TLS and plain connections; its certificate is signed by
`.test-secrets/tls/ca.pem` for the names `localhost` and `mongo7` (deliberately not
`127.0.0.1`: use the host `localhost` for Verify-full).

| | Step | Expected | Automated |
|---|---|---|---|
| [ ] | Host `localhost`, TLS **Verify-full**, CA `.test-secrets/tls/ca.pem` | Connects | `tls_verify_full_with_ca_file` |
| [ ] | The same without the CA file | Refused as an untrusted certificate (the test CA is not in the Mozilla roots); no host name or certificate text in the message | `tls_verify_full_without_ca_fails` |
| [ ] | TLS **Require** without a CA | Connects (encrypted, certificate not checked) | `tls_require_accepts_unknown_ca` |
| [ ] | The TLS mode list | Disable, Require, Verify-full only; CA… but no client certificate fields | `default_port_and_tls_by_host` |

## 4. SSH

| | Step | Expected | Automated |
|---|---|---|---|
| [ ] | Host `mongo7`, port 27017, TLS Disable, **Over SSH** `127.0.0.1:2222`, user `tunnel`, password `tunnel-pass` | Host key prompt, then connects through the tunnel | `through_ssh_tunnel` |
| [ ] | Tick **SRV record** with SSH on | **Over SSH** is disabled with the explanation; a saved one is refused before the SSH server is contacted | `ssh_refuses_verify_full_srv_and_multi_host`, `mongo_refusals_come_before_the_tunnel`, `mongo_tunnel_checks` |
| [ ] | Import `mongodb+srv://u@cluster.example.com/shop` then tick Over SSH | Refused with the message about one host | same |
| [ ] | TLS **Verify-full** through SSH | Refused with "use require … or disable" | same |

## 5. Queries (collection `orders`)

| | Step | Expected | Automated |
|---|---|---|---|
| [ ] | Open `orders` | Documents sorted by `_id`; bottom bar "1–… of 300 documents"; **Read only** badge | `pages_follow_id_order_without_sort`, `counts_estimate_then_capped_exact` |
| [ ] | Filter `{ status: 'paid' }`, Find | Only paid orders; the count follows | `filter_projection_collation_hint_skip_limit` |
| [ ] | Options: Project `{ number: 1, total: 1 }`, Sort `{ total: -1 }`, Skip 5, Limit 10 | Applied as typed | `filter_projection_collation_hint_skip_limit`, `user_sort_is_sent_as_is` |
| [ ] | Filter `{ $where: 'true' }` | Refused under Filter, nothing sent | `invalid_input_names_the_field`, `hostile_input_never_writes` |
| [ ] | Filter `{ status: ` (broken) | The error names the field, the bar keeps the text | `invalid_input_names_the_field` |
| [ ] | Right-click a `customerId` cell ▸ **Filter by this value** | The filter is added and run | `filter_by_value_appends_condition_and_runs`, `filter_with_reaches_odd_names` |
| [ ] | Open the view `paid_orders` | Pages in the view's order; `itemCount` column | `view_pages_and_counts` |

## 6. The three views

| | Step | Expected | Automated |
|---|---|---|---|
| [ ] | **Table**: columns `items`, `shipping` | Arrays and sub-documents shown cut, one line; `customers`: `loyalty` tells a number, `"gold"`, `null` and an absent field apart | `heterogeneous_fields_and_odd_names` |
| [ ] | **JSON** | Relaxed Extended JSON per document; prices as `{"$numberDecimal": …}` | `DocumentJsonView.test.tsx` |
| [ ] | **Tree** | Each field with its BSON type (Decimal128, Date, Int32…); nested levels open lazily | `DocumentTreeView.test.tsx` |
| [ ] | `Ctrl+I` on a row | The whole document in the right panel; **Copy document** | `typed_ids_round_trip` |
| [ ] | Screenshot of each view | attach | — |

## 7. History and favorites

| | Step | Expected | Automated |
|---|---|---|---|
| [ ] | Run three different filters, open **History** | Newest first, no duplicates; a click puts the query back and runs it | `records_dedups_and_keeps_20` (`mongo_queries.rs`), `QueryHistory.test.tsx` |
| [ ] | Star one, name it, rename it | Listed under Favorites; survives **Clear history** and an app restart | `QueryHistory.test.tsx` |
| [ ] | **Clear history** | Asks first; recent ones gone, favorites stay | same |

## 8. Structure

| | Step | Expected | Automated |
|---|---|---|---|
| [ ] | `orders`, `Alt+2` | Statistics; indexes `_id_`, `paid_by_customer` (Partial filter `status: "paid"`), `pending_expiry` (TTL 0 s), `number_unique` (unique), with sizes and usage | `indexes_with_properties_and_usage` |
| [ ] | `customers`, `Alt+2` | Validation: level strict, action error, the `$jsonSchema` rules | `validation_rules_level_and_action` |
| [ ] | `paid_orders`, `Alt+2` | View on `orders` and its pipeline | `view_shows_source_and_pipeline` |
| [ ] | As `reader` | Parts the account may not read say "Not available with this account", never 0 | `stats_missing_rights_degrade_gracefully` |
| [ ] | Rest the pointer on `orders` in the sidebar, then on the database picker | Statistics tooltips | `ObjectSidebar.test.tsx`, `SidebarFooter.test.tsx` |

## 9. Explain and export

| | Step | Expected | Automated |
|---|---|---|---|
| [ ] | Filter `{ status: 'paid' }`, **Explain** | "Full collection scan" note; counts examined / returned | `explain_reports_index_or_collscan`, `explain_is_the_sent_query` |
| [ ] | Filter `{ customerId: 7, status: 'paid' }`, Sort `{ createdAt: -1 }`, Explain | Index used: `paid_by_customer` | `explain_reports_index_or_collscan` |
| [ ] | **Export…** ▸ every document, JSON canonical | The save dialog opens (from the app, no path typed); the file holds `$numberDecimal` prices | `export_json_all_streams`, `export_canonical_round_trips_types` |
| [ ] | **Export…** ▸ this page, CSV, columns `number`, `items` | `items` written as JSON in its cell | `export_csv_flattens_and_escapes`, `export_page_scope` |
| [ ] | Cancel an export of every document | No file left, no part file | `export_cancel_leaves_no_file_and_no_cursor` |

## 10. Cancelling a slow query

Create a large collection first (the automated test makes its own and drops it), and drop it
afterwards:
`docker exec tablemax-test-mongo7-1 mongosh --quiet -u root -p tablemax --authenticationDatabase admin shop --eval 'db.big.insertMany(Array.from({length: 200000}, (_, i) => ({i, r: (i * 7919) % 200000})))'`
… then `--eval 'db.big.drop()'`. In TableMax, open `big` (Reload the sidebar first).

| | Step | Expected | Automated |
|---|---|---|---|
| [ ] | `big`: Sort `{ r: -1 }`, Find, then **Cancel** within a second | "Query cancelled.", the UI never froze, the next Find works | `cancel_slow_find`, `cancel_returns_at_once` |
| [ ] | Max time (ms) `1` on the same query | A clear time-limit message | `max_time_ms_expired_is_reported` |

## 11. Nothing writes

| | Step | Expected | Automated |
|---|---|---|---|
| [ ] | Look for any edit: cell double-click, `Ctrl+S`, + Row, Delete, structure edit, import into the collection, a SQL query tab | Nothing edits; `Ctrl+S` commits nothing; no query tab | `every_workspace_command_on_a_non_sql_workspace`, `export_refuses_documents`, `the_read_path_calls_no_write_api`, `sends_only_fixed_reads`, explain `method_calls`, WorkspaceView "Mod+S commits nothing on a collection tab" |
| [ ] | Tag the connection `prod` | The PROD badge shows; nothing asks for a confirmation, since nothing is written | — |
