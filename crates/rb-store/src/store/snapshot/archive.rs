//! v2 is a JSON array: header, then each table descriptor followed by exactly
//! its declared number of rows, and a final integrity receipt. Only compiled
//! column names reach SQL. No archive-supplied DDL or database image is opened.
use super::*;
use rusqlite::types::{Value as Sql, ValueRef};
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use sha2::{Digest, Sha256};
use std::io::{BufRead, Read, Write};

#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct Header {
    version: u8,
    kind: String,
    namespace: String,
    site_id: String,
    created_at: chrono::DateTime<chrono::Utc>,
    migrations: Vec<String>,
    model: String,
    dimensions: usize,
    representation: String,
    layout: String,
    metric: String,
}

struct Section {
    table: &'static str,
    columns: &'static str,
    predicate: String,
    order: &'static str,
}

fn sections(version: usize) -> Vec<Section> {
    let mut tables=vec![
        Section {
            table: "memories",
            columns: concat!("memory_id,namespace,created_at,updated_at,content,summary,keywords,tags,context,",
                "memory_type,importance,confidence,related_files,access_count,last_accessed_at,archived_at,",
                "superseded_by,embedding_model,embedding_input_version,origin_user,origin_host,origin_agent,",
                "origin_source,session_id,base_importance,trust_class,origin_channel,human_curated,legacy_unknown,choice_key"),
            predicate: "namespace=?1".into(),
            order: "memory_id",
        },
        Section {
            table: "memory_links",
            columns: if version>=20 {"source_id,target_id,link_type,strength,reason,created_at,base_strength,is_similarity_hint"}
                else {"source_id,target_id,link_type,strength,reason,created_at,base_strength"},
            predicate: "source_id IN (SELECT memory_id FROM memories WHERE namespace=?1)".into(),
            order: "source_id,target_id,link_type",
        },
        Section {
            table:"memory_anchors",columns:"id,memory_id,namespace,kind,path,start_line,end_line,ref,file_hash,range_hash",
            predicate:"namespace=?1".into(),order:"id",
        },
        Section {
            table:"anchor_observations",columns:"anchor_id,namespace,memory_id,status,current_hash,current_range_hash,head_commit,worktree_clean,observed_at",
            predicate:"namespace=?1".into(),order:"anchor_id",
        },
        Section {
            table:"memory_feedback",columns:"id,memory_id,namespace,kind,principal,at",
            predicate:"memory_id IN (SELECT memory_id FROM memories WHERE namespace=?1)".into(),order:"id",
        },
        Section {
            table:"memory_oplog",columns:"seq,site_id,op,memory_id,namespace,at,details",
            predicate:format!("memory_id IN (SELECT memory_id FROM memories WHERE namespace=?1)
                OR seq IN (SELECT seq FROM ({PURGE_OWNERS}) WHERE namespace=?1)"),order:"seq",
        },
        Section {
            table:"review_state",columns:"item_key,namespace,reviewed_at,snooze_until,reviewed_seq",
            predicate:"namespace=?1".into(),order:"item_key",
        },
        Section {
            table:"remember_requests",columns:"namespace,request_id,memory_id,args_digest,created_at",
            predicate:"namespace=?1".into(),order:"request_id",
        },
        Section {
            table:"memory_vectors",columns:"memory_id,namespace,embedding",
            predicate:"memory_id IN (SELECT memory_id FROM memories WHERE namespace=?1 AND archived_at IS NULL
                AND embedding_model=(SELECT value FROM meta WHERE key='embedding_model')
                AND embedding_input_version=(SELECT value FROM meta WHERE key='embedding_input_version'))".into(),
            order:"memory_id",
        },
    ];
    if version >= 21 {
        tables.push(Section {
            table: "purged_dependencies",
            columns: "dependent_id,source_id,purge_seq,at",
            predicate: "dependent_id IN (SELECT memory_id FROM memories WHERE namespace=?1)".into(),
            order: "dependent_id,source_id",
        });
    }
    tables
}

// A valid migration ledger is necessary but cannot detect an out-of-band
// schema addition. Never silently omit an unknown authoritative field.
pub(super) fn check_inventory(conn: &Connection, version: usize) -> Result<()> {
    let tables = sections(version);
    let mut stmt=conn.prepare("SELECT name FROM pragma_table_list WHERE schema='main' AND type IN ('table','virtual') AND name NOT LIKE 'sqlite_%'").map_err(storage_err)?;
    let mut rows = stmt.query([]).map_err(storage_err)?;
    let mut seen = 0;
    while let Some(row) = rows.next().map_err(storage_err)? {
        let name: String = row.get(0).map_err(storage_err)?;
        if matches!(
            name.as_str(),
            "_migrations"
                | "meta"
                | "memories_fts"
                | "recall_revision"
                | "memory_vectors_info"
                | "memory_vectors_chunks"
                | "memory_vectors_rowids"
                | "memory_vectors_vector_chunks00"
        ) {
            continue;
        }
        let section = tables
            .iter()
            .find(|s| s.table == name)
            .ok_or_else(|| invalid("unclassified table"))?;
        let columns: String = conn
            .query_row(
                "SELECT group_concat(name,',') FROM pragma_table_info(?1)",
                [&name],
                |r| r.get(0),
            )
            .map_err(storage_err)?;
        if columns != section.columns {
            return Err(invalid(&format!("unexpected columns in {name}")));
        }
        seen += 1;
    }
    if seen != tables.len() {
        return Err(invalid("missing required table"));
    }
    Ok(())
}

#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct Descriptor {
    table: String,
    columns: String,
    rows: usize,
}

fn io(e: std::io::Error) -> Error {
    Error::from_io(&e)
}
fn codec(e: serde_json::Error) -> Error {
    Error::Serialization(e.to_string())
}

// Frame sizes are independent of UDS limits. Bound each input line before
// allocating; an oversize legacy record fails the entire publication.
const LINE_LIMIT: u64 = 256 * 1024 * 1024;
#[derive(Default)]
struct Stream {
    hash: Sha256,
    bytes: u64,
    buf: Vec<u8>,
}
impl Stream {
    fn account(&mut self) {
        self.hash.update(&self.buf);
        self.bytes += self.buf.len() as u64;
    }
    fn write(&mut self, out: &mut impl Write, value: &impl Serialize) -> Result<()> {
        self.buf.clear();
        serde_json::to_writer(&mut self.buf, value).map_err(codec)?;
        self.buf.extend_from_slice(b",\n");
        if self.buf.len() as u64 > LINE_LIMIT {
            return Err(invalid("record exceeds recovery size limit"));
        }
        self.account();
        out.write_all(&self.buf).map_err(io)
    }
    fn read<T: serde::de::DeserializeOwned>(&mut self, input: &mut impl BufRead) -> Result<T> {
        self.buf.clear();
        input
            .take(LINE_LIMIT)
            .read_until(b'\n', &mut self.buf)
            .map_err(io)?;
        self.account();
        let data = self
            .buf
            .strip_suffix(b",\n")
            .ok_or_else(|| invalid("truncated or oversized frame"))?;
        serde_json::from_slice(data).map_err(codec)
    }
    fn receipt(self, counts: Vec<(&str, usize, u64)>) -> Value {
        json!({"bytes":self.bytes,"sections":counts,"sha256":format!("{:x}",self.hash.finalize())})
    }
}

// A deleted link can still name a foreign target in the surviving source's log.
// Match the archive's current owners, including tombstones moved across renames.
fn check_event_endpoints(conn: &Connection, scope: &str) -> Result<()> {
    let missing: bool = conn.query_row(
        &format!("SELECT EXISTS(
            SELECT json_extract(o.details, CASE WHEN o.op='supersede' THEN '$.new' ELSE '$.target' END)
            FROM memory_oplog o JOIN memories m USING(memory_id)
            WHERE m.namespace=?1 AND o.op IN ('link','unlink','supersede','set_link_strength')
            EXCEPT SELECT memory_id FROM memories WHERE namespace=?1
            EXCEPT SELECT memory_id FROM ({PURGE_OWNERS}) WHERE namespace=?1
        )"),
        [scope], |row| row.get(0),
    ).map_err(storage_err)?;
    if missing {
        return Err(invalid("missing or out-of-scope historical reference"));
    }
    Ok(())
}

impl SnapshotReader {
    pub fn write_recovery(&self, ns: &Namespace, mut out: impl Write) -> Result<usize> {
        let conn = &self.store.conn;
        let scope = ns.as_db_string();
        check_edges(conn, &scope)?;
        check_event_endpoints(conn, &scope)?;
        let mut stream = Stream::default();
        out.write_all(b"[\n").map_err(io)?;
        let header = Header {
            kind: "rusty-brain-recovery".into(),
            version: 2,
            namespace: scope.clone(),
            site_id: self.site_id().into(),
            created_at: chrono::Utc::now(),
            migrations: self.checksums.clone(),
            model: self.model.clone(),
            dimensions: self.store.embedding_dim,
            representation: required(conn, "embedding_input_version")?,
            layout: VECTOR_SCHEMA_VERSION.into(),
            metric: "cosine".into(),
        };
        stream.write(&mut out, &header)?;
        let mut counts = Vec::new();
        let mut total = 0;
        for Section {
            table,
            columns,
            predicate,
            order,
        } in sections(self.checksums.len())
        {
            let rows: usize = conn
                .query_row(
                    &format!("SELECT count(*) FROM {table} WHERE {predicate}"),
                    [&scope],
                    |r| r.get(0),
                )
                .map_err(storage_err)?;
            stream.write(
                &mut out,
                &Descriptor {
                    table: table.into(),
                    columns: columns.into(),
                    rows,
                },
            )?;
            let start = stream.bytes;
            let projection = if matches!(table, "memory_oplog" | "memory_feedback") {
                columns.replace(",namespace,", ",?1 AS namespace,")
            } else {
                columns.into()
            };
            let mut stmt = conn
                .prepare(&format!(
                    "SELECT {projection} FROM {table} WHERE {predicate} ORDER BY {order}"
                ))
                .map_err(storage_err)?;
            let width = stmt.column_count();
            let mut cursor = stmt.query([&scope]).map_err(storage_err)?;
            let mut actual = 0;
            let mut values = Vec::with_capacity(width);
            while let Some(row) = cursor.next().map_err(storage_err)? {
                values.clear();
                for col in 0..width {
                    values.push(match row.get_ref(col).map_err(storage_err)? {
                        ValueRef::Null => Value::Null,
                        ValueRef::Integer(i) => Value::from(i),
                        ValueRef::Real(x) if x.is_finite() => Value::from(x),
                        ValueRef::Text(s) => Value::from(
                            std::str::from_utf8(s).map_err(|_| invalid("non UTF-8 field"))?,
                        ),
                        ValueRef::Blob(b) if table == "memory_vectors" && col == 2 => {
                            Value::from(hex_bytes(b))
                        }
                        _ => return Err(invalid("invalid field type")),
                    });
                }
                stream.write(&mut out, &values)?;
                actual += 1;
            }
            if actual != rows {
                return Err(invalid("incomplete section"));
            }
            if table == "memories" {
                total = rows;
            }
            counts.push((table, rows, stream.bytes - start));
        }
        serde_json::to_writer(&mut out, &stream.receipt(counts)).map_err(codec)?;
        out.write_all(b"\n]\n").map_err(io)?;
        out.flush().map_err(io)?;
        Ok(total)
    }
}

fn hex_bytes(bytes: &[u8]) -> String {
    const HEX: &[u8] = b"0123456789abcdef";
    let mut s = String::with_capacity(bytes.len() * 2);
    for &b in bytes {
        s.push(HEX[(b >> 4) as usize] as char);
        s.push(HEX[(b & 15) as usize] as char);
    }
    s
}
fn vector(s: &str, dim: usize) -> Result<Vec<u8>> {
    if s.len() != dim * 8 || !s.is_ascii() {
        return Err(invalid("wrong vector length"));
    }
    let bytes = (0..s.len())
        .step_by(2)
        .map(|i| u8::from_str_radix(&s[i..i + 2], 16).map_err(|_| invalid("invalid vector")))
        .collect::<Result<Vec<_>>>()?;
    if bytes
        .as_chunks::<4>()
        .0
        .iter()
        .any(|b| !f32::from_le_bytes(*b).is_finite())
    {
        return Err(invalid("nonfinite vector"));
    }
    Ok(bytes)
}

fn validate_rows(store: &SqliteStore, ns: &Namespace) -> Result<()> {
    let conn = &store.conn;
    let bad:bool=conn.query_row("SELECT EXISTS(SELECT 1 FROM pragma_foreign_key_check)
        OR EXISTS(SELECT 1 FROM memories WHERE (superseded_by IS NOT NULL AND archived_at IS NULL) OR memory_id=superseded_by OR access_count<0 OR base_importance NOT BETWEEN 1 AND 10)
        OR EXISTS(SELECT 1 FROM memory_links WHERE source_id=target_id)
        OR EXISTS(SELECT 1 FROM anchor_observations o JOIN memory_anchors a ON a.id=o.anchor_id WHERE a.memory_id!=o.memory_id OR a.file_hash IS NULL)
        OR EXISTS(SELECT 1 FROM memory_feedback f LEFT JOIN memories m USING(memory_id) WHERE m.memory_id IS NULL)
        OR EXISTS(SELECT 1 FROM memory_vectors v LEFT JOIN memories m USING(memory_id) WHERE m.memory_id IS NULL OR m.archived_at IS NOT NULL OR m.embedding_model!=(SELECT value FROM meta WHERE key='embedding_model') OR m.embedding_input_version!=(SELECT value FROM meta WHERE key='embedding_input_version'))
        OR EXISTS(SELECT 1 FROM memory_oplog o LEFT JOIN memories m USING(memory_id) WHERE o.seq<=0 OR (o.op='purge')!=(m.memory_id IS NULL))
        OR EXISTS(SELECT 1 FROM memory_oplog WHERE op='purge' GROUP BY memory_id HAVING count(*)>1)
        OR EXISTS(SELECT 1 FROM memory_oplog o JOIN memories m USING(memory_id) WHERE (o.op IN ('archive','supersede') AND m.archived_at IS NULL)
            OR (o.op='supersede' AND m.superseded_by IS NOT NULL AND m.superseded_by IS NOT json_extract(o.details,'$.new')))
        OR EXISTS(SELECT 1 FROM purged_dependencies p LEFT JOIN memory_oplog o ON o.seq=p.purge_seq WHERE o.seq IS NULL OR o.op!='purge' OR o.memory_id!=p.source_id OR o.at!=p.at)
        OR EXISTS(SELECT 1 FROM remember_requests r WHERE NOT EXISTS(SELECT 1 FROM memories WHERE memory_id=r.memory_id) AND NOT EXISTS(SELECT 1 FROM memory_oplog WHERE memory_id=r.memory_id AND op='purge'))",[],|r|r.get(0)).map_err(storage_err)?;
    if bad {
        return Err(invalid("inconsistent lifecycle, partition or reference"));
    }
    // A valid chain ends at a row without a successor. Count reachable rows
    // backwards instead of walking every predecessor's chain separately.
    let cyclic:bool=conn.query_row("WITH RECURSIVE chain(id) AS (SELECT memory_id FROM memories WHERE superseded_by IS NULL UNION ALL SELECT memory_id FROM memories m JOIN chain ON m.superseded_by=chain.id) SELECT (SELECT count(*) FROM chain)!=(SELECT count(*) FROM memories)",[],|r|r.get(0)).map_err(storage_err)?;
    if cyclic {
        return Err(invalid("cyclic supersession"));
    }
    let mut stmt = conn
        .prepare("SELECT * FROM memories ORDER BY memory_id")
        .map_err(storage_err)?;
    let mut rows = stmt.query([]).map_err(storage_err)?;
    while let Some(row) = rows.next().map_err(storage_err)? {
        let note = row_to_bare_note(row)?;
        if note.namespace != *ns {
            return Err(invalid("foreign record"));
        }
    }
    let mut stmt = conn
        .prepare("SELECT DISTINCT memory_id FROM memory_anchors")
        .map_err(storage_err)?;
    let mut rows = stmt.query([]).map_err(storage_err)?;
    while let Some(row) = rows.next().map_err(storage_err)? {
        let id = parse_id(&row.get::<_, String>(0).map_err(storage_err)?)?;
        let note = store
            .get_memory(&id)?
            .ok_or_else(|| invalid("missing anchor owner"))?;
        for a in note.anchors {
            a.validate()?;
        }
    }
    let mut known=conn.prepare("SELECT EXISTS(SELECT 1 FROM memories WHERE memory_id=?1) OR EXISTS(SELECT 1 FROM memory_oplog WHERE memory_id=?1 AND op='purge')").map_err(storage_err)?;
    let mut check = |id: &str| -> Result<()> {
        parse_id(id)?;
        if !known
            .query_row([id], |r| r.get::<_, bool>(0))
            .map_err(storage_err)?
        {
            return Err(invalid("missing historical reference"));
        }
        Ok(())
    };
    let mut stmt = conn
        .prepare("SELECT item_key FROM review_state")
        .map_err(storage_err)?;
    let mut rows = stmt.query([]).map_err(storage_err)?;
    while let Some(row) = rows.next().map_err(storage_err)? {
        let key: String = row.get(0).map_err(storage_err)?;
        let (reason, ids) = key.split_once(':').ok_or_else(|| invalid("review key"))?;
        let reason: rb_types::ReviewReason =
            serde_json::from_value(Value::String(reason.into())).map_err(codec)?;
        let mut members = Vec::new();
        for id in ids.split(':') {
            check(id)?;
            members.push(parse_id(id)?);
        }
        let pair = matches!(
            reason,
            rb_types::ReviewReason::Contradiction | rb_types::ReviewReason::NearDuplicate
        );
        if members.len() != 1 + usize::from(pair)
            || rb_types::review_item_key(reason, &members) != key
        {
            return Err(invalid("invalid review identity"));
        }
    }
    check_event_endpoints(conn, &ns.as_db_string())
}

/// Validated, caller-owned private staging store. Its path must be new.
pub struct RecoverySnapshot {
    store: SqliteStore,
    header: Header,
    rows: usize,
}
impl RecoverySnapshot {
    pub fn site_id(&self) -> &str {
        &self.header.site_id
    }
    pub fn count(&self) -> usize {
        self.rows
    }
    /// The caller must hold the database admission guard for any real write.
    pub fn install(&self, path: &Path, ns: &Namespace, dry_run: bool) -> Result<(usize, usize)> {
        if self.header.namespace != ns.as_db_string() {
            return Err(invalid("namespace mismatch"));
        }
        if path.try_exists().map_err(io)? && path.metadata().map_err(io)?.len() > 0 {
            let target = SnapshotReader::open(path)?;
            if target.model != self.header.model
                || target.store.embedding_dim != self.header.dimensions
                || target.checksums.len() != crate::migrations::snapshot_checksums()?.len()
                || required(&target.store.conn, "embedding_input_version")?
                    != self.header.representation
            {
                return Err(invalid("target schema or embedding space differs"));
            }
            if dry_run {
                target
                    .store
                    .conn
                    .execute_batch("ROLLBACK")
                    .map_err(storage_err)?;
                return target.store.recover_namespace(&self.store, ns, true);
            }
        } else if dry_run {
            return Ok((self.rows, 0));
        }
        let target =
            SqliteStore::open_with_model(path, self.header.dimensions, &self.header.model)?;
        target.recover_namespace(&self.store, ns, false)
    }
    pub fn read(mut input: impl BufRead, ns: &Namespace, stage: &Path) -> Result<Self> {
        let mut start = [0; 2];
        input.read_exact(&mut start).map_err(io)?;
        if &start != b"[\n" {
            return Err(invalid("expected v2 recovery JSON, not portable import"));
        }
        let mut stream = Stream::default();
        let header: Header = stream.read(&mut input)?;
        check_schema(&header.migrations)?;
        if header.kind != "rusty-brain-recovery"
            || header.version != 2
            || header.namespace != ns.as_db_string()
            || header.model.trim().is_empty()
            || header.layout != VECTOR_SCHEMA_VERSION
            || header.metric != "cosine"
            || !(1..=65536).contains(&header.dimensions)
        {
            return Err(invalid("scope, version or vector space"));
        }
        parse_id(&header.site_id)?;
        use std::os::unix::fs::OpenOptionsExt;
        std::fs::OpenOptions::new()
            .create_new(true)
            .write(true)
            .mode(0o600)
            .open(stage)
            .map_err(io)?;
        let store = SqliteStore::open_with_model(stage, header.dimensions, &header.model)?;
        if required(&store.conn, "embedding_input_version")? != header.representation {
            return Err(invalid("unsupported input representation"));
        }
        let tx = store.conn.unchecked_transaction().map_err(storage_err)?;
        tx.execute_batch("PRAGMA defer_foreign_keys=ON")
            .map_err(storage_err)?;
        let mut counts = Vec::new();
        let mut rows = 0;
        for section in sections(header.migrations.len()) {
            let desc: Descriptor = stream.read(&mut input)?;
            if desc.table != section.table || desc.columns != section.columns {
                return Err(invalid("missing or mismatched section"));
            }
            let start = stream.bytes;
            let cols: Vec<_> = section.columns.split(',').collect();
            let binds = vec!["?"; cols.len()].join(",");
            let mut insert = tx
                .prepare(&format!(
                    "INSERT INTO {} ({}) VALUES ({binds})",
                    section.table, section.columns
                ))
                .map_err(storage_err)?;
            let mut params = Vec::with_capacity(cols.len());
            for _ in 0..desc.rows {
                let values: Vec<Value> = stream.read(&mut input)?;
                if values.len() != cols.len() {
                    return Err(invalid("row width"));
                }
                if section.table == "memory_anchors" {
                    let kind = rb_types::parse_anchor_kind(
                        values[3].as_str().ok_or_else(|| invalid("anchor kind"))?,
                    )?;
                    let (value, unused) = if kind == rb_types::AnchorKind::File {
                        (&values[4], &values[7])
                    } else {
                        (&values[7], &values[4])
                    };
                    let raw = value.as_str().ok_or_else(|| invalid("anchor value"))?;
                    if !unused.is_null()
                        || raw.is_empty()
                        || rb_types::normalize_anchor_value(kind, raw) != raw
                    {
                        return Err(invalid("noncanonical anchor"));
                    }
                }
                params.clear();
                for (k, v) in cols.iter().copied().zip(values) {
                    if matches!(
                        k,
                        "memory_id"
                            | "site_id"
                            | "source_id"
                            | "target_id"
                            | "dependent_id"
                            | "embedding"
                            | "request_id"
                            | "args_digest"
                            | "item_key"
                    ) && !v.is_string()
                    {
                        return Err(invalid("missing or non-text identity"));
                    }
                    if matches!(k, "id" | "seq" | "anchor_id" | "purge_seq")
                        && !v.as_i64().is_some_and(|n| n > 0)
                    {
                        return Err(invalid("invalid storage key"));
                    }
                    if matches!(
                        k,
                        "legacy_unknown"
                            | "human_curated"
                            | "is_similarity_hint"
                            | "worktree_clean"
                    ) && !matches!(v.as_i64(), Some(0 | 1))
                    {
                        return Err(invalid("invalid flag"));
                    }
                    if k == "namespace" && v != header.namespace {
                        return Err(invalid("foreign namespace"));
                    }
                    let field = match v {
                        Value::String(s) if k == "embedding" => {
                            Sql::Blob(vector(&s, header.dimensions)?)
                        }
                        Value::String(s) => {
                            match k {
                                "memory_id" | "site_id" | "source_id" | "target_id"
                                | "dependent_id" | "superseded_by" => {
                                    if parse_id(&s)?.to_string() != s {
                                        return Err(invalid("noncanonical identity"));
                                    }
                                }
                                "choice_key" if rb_types::normalize_choice_key(&s)? != s => {
                                    return Err(invalid("unnormalized choice"))
                                }
                                "request_id" => rb_types::validate_request_id(&s)?,
                                "args_digest" | "file_hash" | "range_hash" | "current_hash"
                                | "current_range_hash"
                                    if !rb_types::is_content_hash(&s) =>
                                {
                                    return Err(invalid("malformed digest"))
                                }
                                _ => {}
                            }
                            Sql::Text(s)
                        }
                        Value::Number(n) if n.is_i64() => {
                            Sql::Integer(n.as_i64().ok_or_else(|| invalid("integer"))?)
                        }
                        Value::Number(n) if n.is_f64() => {
                            Sql::Real(n.as_f64().ok_or_else(|| invalid("real"))?)
                        }
                        Value::Null => Sql::Null,
                        _ => return Err(invalid("unexpected field")),
                    };
                    params.push(field);
                }
                insert
                    .execute(rusqlite::params_from_iter(&params))
                    .map_err(storage_err)?;
            }
            if section.table == "memories" {
                rows = desc.rows;
            }
            counts.push((section.table, desc.rows, stream.bytes - start));
        }
        let mut end = Vec::new();
        input.take(65536).read_to_end(&mut end).map_err(io)?;
        let mut expected = serde_json::to_vec(&stream.receipt(counts)).map_err(codec)?;
        expected.extend_from_slice(b"\n]\n");
        if end != expected {
            return Err(invalid("incomplete snapshot or integrity mismatch"));
        }
        validate_rows(&store, ns)?;
        tx.commit().map_err(storage_err)?;
        Ok(Self {
            store,
            header,
            rows,
        })
    }
}
