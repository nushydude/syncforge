#[cfg(test)]
use std::sync::atomic::Ordering;

use rusqlite::{params, params_from_iter, types::Value, Connection};

use super::db::{decode_cursor, encode_cursor, path_key_upper_bound, row_to_entry, sql_error};
use super::models::{
    CachedAggregate, EntryPage, EntryRow, IssuePage, IssueRow, MapTile, QueryAggregate,
    QueryRequest, ScanSnapshot, ScanStatus, SnifferError, Summary,
};
use super::{SnifferService, AGGREGATE_CACHE_CAPACITY, MAX_AGGREGATE_KEY_BYTES, PAGE_MAX};

impl SnifferService {
    pub fn query(&self, q: QueryRequest) -> Result<EntryPage, SnifferError> {
        let _publication = self.publication.lock().map_err(|e| sql_error("query", e))?;
        self.query_published(q).map(|(page, _)| page)
    }

    fn query_aggregate(
        &self,
        db: &Connection,
        snapshot: &ScanSnapshot,
        filters: &str,
        values: &[Value],
    ) -> Result<QueryAggregate, SnifferError> {
        // Active scans can commit rows between published progress revisions.
        let cacheable = matches!(
            snapshot.status,
            ScanStatus::Completed | ScanStatus::Cancelled | ScanStatus::Failed
        ) && values.iter().fold(filters.len(), |bytes, value| {
            bytes.saturating_add(match value {
                Value::Text(text) => text.len(),
                _ => std::mem::size_of::<Value>(),
            })
        }) <= MAX_AGGREGATE_KEY_BYTES;
        let mut cache = self.aggregates.lock().map_err(|e| sql_error("query", e))?;
        if cacheable {
            if let Some(index) = cache.iter().position(|item| {
                item.generation == snapshot.generation_id
                    && item.revision == snapshot.revision
                    && item.filters == filters
                    && item.values == values
            }) {
                let entry = cache.remove(index).expect("located aggregate");
                let aggregate = entry.aggregate;
                cache.push_back(entry);
                return Ok(aggregate);
            }
        }
        #[cfg(test)]
        self.aggregate_reads.fetch_add(1, Ordering::Relaxed);
        let aggregate = db
            .query_row(
                &format!("SELECT COUNT(*),COALESCE(SUM(size),0),COUNT(CASE WHEN size=0 THEN 1 END) FROM nodes WHERE {filters}"),
                params_from_iter(values.iter()),
                |row| Ok(QueryAggregate { count: row.get(0)?, bytes: row.get(1)?, empty: row.get(2)? }),
            )
            .map_err(|e| sql_error("query", e))?;
        if cacheable {
            if cache.len() == AGGREGATE_CACHE_CAPACITY {
                cache.pop_front();
            }
            cache.push_back(CachedAggregate {
                generation: snapshot.generation_id.clone(),
                revision: snapshot.revision,
                filters: filters.to_owned(),
                values: values.to_vec(),
                aggregate,
            });
        }
        Ok(aggregate)
    }

    fn query_published(&self, q: QueryRequest) -> Result<(EntryPage, i64), SnifferError> {
        let snapshot = self.validate_generation(&q.scan_id, &q.generation_id)?;
        let limit = q.limit.clamp(1, PAGE_MAX) as usize;
        let signature = serde_json::to_string(&(
            &q.directory_id,
            &q.scope,
            &q.sort_by,
            &q.sort_direction,
            &q.search,
            &q.extension,
            &q.min_size,
            &q.max_size,
            q.modified_from,
            q.modified_to,
            &q.item_kind,
        ))
        .unwrap_or_default();
        let offset = decode_cursor(q.cursor.as_deref(), &q.scan_id, snapshot.revision, &signature)?;
        let directory = q
            .directory_id
            .parse::<i64>()
            .map_err(|_| SnifferError::new("notFound", "query", false, "Invalid directory."))?;
        let db = self.db.lock().map_err(|e| sql_error("query", e))?;
        db.execute(
            "UPDATE scans SET last_accessed=?2 WHERE id=?1",
            params![q.scan_id, crate::now_millis()],
        )
        .map_err(|e| sql_error("query", e))?;
        let dir_key: String = db
            .query_row(
                "SELECT path_key FROM nodes WHERE scan_id=?1 AND id=?2 AND kind='directory'",
                params![q.scan_id, directory],
                |r| r.get(0),
            )
            .map_err(|_| {
                SnifferError::new(
                    "notFound",
                    "query",
                    false,
                    "Directory was not found in this scan.",
                )
            })?;
        let mut conditions = vec!["scan_id=?".to_string(), "id<>?".to_string()];
        let mut values = vec![Value::Text(q.scan_id.clone()), Value::Integer(directory)];
        if q.scope == "subtreeFiles" {
            conditions.push("kind='file' AND path_key >= ? AND path_key < ?".into());
            values.push(Value::Text(dir_key.clone()));
            values.push(Value::Text(path_key_upper_bound(&dir_key)));
        } else {
            conditions.push("parent_id=?".into());
            values.push(Value::Integer(directory));
        }
        if !q.search.is_empty() {
            conditions.push("(name_display LIKE ? ESCAPE '\\' COLLATE NOCASE OR path_display LIKE ? ESCAPE '\\' COLLATE NOCASE)".into());
            let escaped = q.search.replace('\\', "\\\\").replace('%', "\\%").replace('_', "\\_");
            let pattern = Value::Text(format!("%{escaped}%"));
            values.push(pattern.clone());
            values.push(pattern);
        }
        if let Some(extension) = q.extension.as_deref() {
            if extension == "__none__" {
                conditions.push("extension IS NULL".into());
            } else {
                conditions.push("extension=? COLLATE NOCASE".into());
                values.push(Value::Text(extension.trim_start_matches('.').to_lowercase()));
            }
        }
        if let Some(value) = q.min_size.as_deref().and_then(|v| v.parse::<i64>().ok()) {
            conditions.push("size>=?".into());
            values.push(Value::Integer(value));
        }
        if let Some(value) = q.max_size.as_deref().and_then(|v| v.parse::<i64>().ok()) {
            conditions.push("size<=?".into());
            values.push(Value::Integer(value));
        }
        if let Some(value) = q.modified_from {
            conditions.push("modified_at IS NOT NULL AND modified_at>=?".into());
            values.push(Value::Integer(value));
        }
        if let Some(value) = q.modified_to {
            conditions.push("modified_at IS NOT NULL AND modified_at<?".into());
            values.push(Value::Integer(value));
        }
        if let Some(kind) = q.item_kind.as_deref().filter(|kind| *kind != "all") {
            conditions.push("kind=?".into());
            values.push(Value::Text(kind.into()));
        }
        let where_sql = conditions.join(" AND ");
        let QueryAggregate { count, bytes, empty } =
            self.query_aggregate(&db, &snapshot, &where_sql, &values)?;
        let direction = if q.sort_direction == "asc" { "ASC" } else { "DESC" };
        let primary = match q.sort_by.as_str() {
            "name" => format!("name_display COLLATE NOCASE {direction}"),
            "files" => format!("files {direction}"),
            "modified" => format!("modified_at IS NULL ASC,modified_at {direction}"),
            _ => format!("size {direction}"),
        };
        let sql = format!("SELECT id,parent_id,name_display,path_display,kind,size,files,folders,modified_at,state FROM nodes WHERE {where_sql} ORDER BY {primary},name_display COLLATE NOCASE ASC,id ASC LIMIT ? OFFSET ?");
        let mut page_values = values;
        page_values.push(Value::Integer(limit as i64));
        page_values.push(Value::Integer(offset as i64));
        let mut statement = db.prepare(&sql).map_err(|e| sql_error("query", e))?;
        let page = statement
            .query_map(params_from_iter(page_values.iter()), |row| {
                row_to_entry(row, Some(&snapshot.root))
            })
            .map_err(|e| sql_error("query", e))?
            .collect::<Result<Vec<_>, _>>()
            .map_err(|e| sql_error("query", e))?;
        let next = (offset + limit < count as usize)
            .then(|| encode_cursor(&q.scan_id, snapshot.revision, &signature, offset + limit));
        let directory_bytes: String = db
            .query_row("SELECT size FROM nodes WHERE id=?1", [directory], |r| r.get::<_, i64>(0))
            .unwrap_or(0)
            .max(0)
            .to_string();
        Ok((
            EntryPage {
                rows: page,
                next_cursor: next,
                match_count: count.max(0).to_string(),
                matched_bytes: bytes.to_string(),
                directory_bytes,
                revision: snapshot.revision,
                coverage_complete: snapshot.coverage_complete,
                stale: snapshot.stale,
            },
            empty,
        ))
    }

    pub fn node(
        &self,
        scan_id: &str,
        generation: &str,
        node_id: &str,
    ) -> Result<EntryRow, SnifferError> {
        let _publication = self.publication.lock().map_err(|e| sql_error("node", e))?;
        self.node_published(scan_id, generation, node_id)
    }
    fn node_published(
        &self,
        scan_id: &str,
        generation: &str,
        node_id: &str,
    ) -> Result<EntryRow, SnifferError> {
        self.validate_generation(scan_id, generation)?;
        let id = node_id
            .parse::<i64>()
            .map_err(|_| SnifferError::new("notFound", "node", false, "Invalid node."))?;
        let db = self.db.lock().map_err(|e| sql_error("node", e))?;
        db.query_row(
            "SELECT id,parent_id,name_display,path_display,kind,size,files,folders,modified_at,state FROM nodes WHERE scan_id=?1 AND id=?2",
            params![scan_id, id],
            |row| row_to_entry(row, None),
        )
        .map_err(|_| SnifferError::new("notFound", "node", false, "Node was not found."))
    }
    pub fn summary(
        &self,
        scan_id: &str,
        generation: &str,
        directory: &str,
        request: Option<QueryRequest>,
    ) -> Result<Summary, SnifferError> {
        let _publication = self.publication.lock().map_err(|e| sql_error("summary", e))?;
        let snapshot = self.validate_generation(scan_id, generation)?;
        let dir = self.node_published(scan_id, generation, directory)?;
        if dir.kind != "directory" {
            return Err(SnifferError::new(
                "unsupported",
                "summary",
                false,
                "Summary requires a directory.",
            ));
        }
        if let Some(mut query) = request {
            query.scan_id = scan_id.into();
            query.generation_id = generation.into();
            query.directory_id = directory.into();
            query.cursor = None;
            query.limit = 40;
            query.sort_by = "size".into();
            query.sort_direction = "desc".into();
            let (all, zero) = self.query_published(query)?;
            let mut tiles: Vec<MapTile> = all
                .rows
                .iter()
                .filter(|row| row.logical_size != "0")
                .map(|row| MapTile {
                    kind: "entry".into(),
                    node_id: Some(row.node_id.clone()),
                    name: row.name.clone(),
                    logical_size: row.logical_size.clone(),
                    item_count: "1".into(),
                })
                .collect();
            let displayed: u64 =
                tiles.iter().map(|tile| tile.logical_size.parse::<u64>().unwrap_or(0)).sum();
            let omitted = all.matched_bytes.parse::<u64>().unwrap_or(0).saturating_sub(displayed);
            if omitted > 0 {
                tiles.push(MapTile {
                    kind: "other".into(),
                    node_id: None,
                    name: "Other".into(),
                    logical_size: omitted.to_string(),
                    item_count: all
                        .match_count
                        .parse::<u64>()
                        .unwrap_or(0)
                        .saturating_sub(zero.max(0) as u64)
                        .saturating_sub(tiles.len() as u64)
                        .to_string(),
                });
            }
            return Ok(Summary {
                logical_bytes: dir.logical_size.clone(),
                files: dir.files.clone().unwrap_or_default(),
                folders: dir.folders.clone().unwrap_or_default(),
                directory: dir,
                zero_size_count: zero.max(0).to_string(),
                tiles,
                revision: all.revision,
                coverage_complete: all.coverage_complete,
                stale: all.stale,
            });
        }
        let db = self.db.lock().map_err(|e| sql_error("summary", e))?;
        let did = directory.parse::<i64>().unwrap_or(-1);
        let zero: i64 = db
            .query_row(
                "SELECT COUNT(*) FROM nodes WHERE scan_id=?1 AND parent_id=?2 AND size=0",
                params![scan_id, did],
                |r| r.get(0),
            )
            .unwrap_or(0);
        let mut stmt=db.prepare("SELECT id,name_display,size FROM nodes WHERE scan_id=?1 AND parent_id=?2 AND size>0 ORDER BY size DESC,name_display COLLATE NOCASE,id LIMIT 41").map_err(|e|sql_error("summary",e))?;
        let raw = stmt
            .query_map(params![scan_id, did], |r| {
                Ok((r.get::<_, i64>(0)?, r.get::<_, String>(1)?, r.get::<_, i64>(2)?))
            })
            .map_err(|e| sql_error("summary", e))?
            .collect::<Result<Vec<_>, _>>()
            .map_err(|e| sql_error("summary", e))?;
        let mut tiles = raw
            .iter()
            .take(40)
            .map(|(id, name, size)| MapTile {
                kind: "entry".into(),
                node_id: Some(id.to_string()),
                name: name.clone(),
                logical_size: size.to_string(),
                item_count: "1".into(),
            })
            .collect::<Vec<_>>();
        if raw.len() > 40 {
            let omitted:i64=db.query_row("SELECT COALESCE(SUM(size),0) FROM nodes WHERE scan_id=?1 AND parent_id=?2 AND size>0 AND id NOT IN (SELECT id FROM nodes WHERE scan_id=?1 AND parent_id=?2 AND size>0 ORDER BY size DESC,name_display COLLATE NOCASE,id LIMIT 40)",params![scan_id,did],|r|r.get(0)).unwrap_or(0);
            let count:i64=db.query_row("SELECT MAX(COUNT(*)-40,0) FROM nodes WHERE scan_id=?1 AND parent_id=?2 AND size>0",params![scan_id,did],|r|r.get(0)).unwrap_or(0);
            tiles.push(MapTile {
                kind: "other".into(),
                node_id: None,
                name: "Other".into(),
                logical_size: omitted.max(0).to_string(),
                item_count: count.to_string(),
            });
        }
        Ok(Summary {
            logical_bytes: dir.logical_size.clone(),
            files: dir.files.clone().unwrap_or_default(),
            folders: dir.folders.clone().unwrap_or_default(),
            directory: dir,
            zero_size_count: zero.to_string(),
            tiles,
            revision: snapshot.revision,
            coverage_complete: snapshot.coverage_complete,
            stale: snapshot.stale,
        })
    }
    pub fn issues(
        &self,
        scan_id: &str,
        category: Option<&str>,
        cursor: Option<&str>,
        limit: u32,
    ) -> Result<IssuePage, SnifferError> {
        let _publication = self.publication.lock().map_err(|e| sql_error("issues", e))?;
        let offset = cursor.and_then(|v| v.parse::<usize>().ok()).unwrap_or(0);
        let limit = limit.clamp(1, PAGE_MAX) as usize;
        let db = self.db.lock().map_err(|e| sql_error("issues", e))?;
        let total: i64 = db
            .query_row("SELECT issues FROM scans WHERE id=?1", [scan_id], |r| r.get(0))
            .map_err(|_| SnifferError::new("expired", "issues", false, "Scan expired."))?;
        let mut stmt=db.prepare("SELECT id,node_id,category,path_display,code,message FROM issues WHERE scan_id=?1 AND (?2 IS NULL OR category=?2) ORDER BY id LIMIT ?3 OFFSET ?4").map_err(|e|sql_error("issues",e))?;
        let rows = stmt
            .query_map(params![scan_id, category, limit as i64, offset as i64], |r| {
                Ok(IssueRow {
                    id: r.get::<_, i64>(0)?.to_string(),
                    node_id: r.get::<_, Option<i64>>(1)?.map(|v| v.to_string()),
                    category: r.get(2)?,
                    path: r.get(3)?,
                    code: r.get(4)?,
                    message: r.get(5)?,
                })
            })
            .map_err(|e| sql_error("issues", e))?
            .collect::<Result<Vec<_>, _>>()
            .map_err(|e| sql_error("issues", e))?;
        let retained: i64 = db
            .query_row("SELECT COUNT(*) FROM issues WHERE scan_id=?1", [scan_id], |r| r.get(0))
            .unwrap_or(0);
        let matching: i64 = db
            .query_row(
                "SELECT COUNT(*) FROM issues WHERE scan_id=?1 AND (?2 IS NULL OR category=?2)",
                params![scan_id, category],
                |r| r.get(0),
            )
            .map_err(|e| sql_error("issues", e))?;
        let next =
            (offset + rows.len() < matching as usize).then(|| (offset + rows.len()).to_string());
        Ok(IssuePage {
            rows,
            next_cursor: next,
            total: total.to_string(),
            omitted_details: (total - retained).max(0).to_string(),
        })
    }

    pub(super) fn validate_generation(
        &self,
        scan_id: &str,
        generation: &str,
    ) -> Result<ScanSnapshot, SnifferError> {
        let s = self
            .get(Some(scan_id))?
            .ok_or_else(|| SnifferError::new("expired", "query", false, "Scan expired."))?;
        if s.generation_id != generation {
            return Err(SnifferError::new("expired", "query", false, "Scan generation expired."));
        }
        Ok(s)
    }
}
