//! Paste usage statistics and history promotion transactions.

use std::collections::HashMap;
use std::time::Duration;

use cbx_model::{ClipItemId, StorageError};
use rusqlite::{ErrorCode, OptionalExtension, Transaction, TransactionBehavior, params};

use crate::history_repo::{ClipRepo, SQLITE_BUSY_TIMEOUT_MS};

const MAX_TRACKED_PASTE_APPS: usize = 32;

impl ClipRepo<'_> {
    /// Records paste statistics and optionally promotes an unpinned item.
    pub fn record_paste_usage(
        &self,
        id: ClipItemId,
        target_app_name: Option<&str>,
        now_ms: i64,
        move_to_top: bool,
    ) -> Result<bool, StorageError> {
        let mut conn = self.lock_conn()?;
        let tx = conn
            .transaction_with_behavior(TransactionBehavior::Immediate)
            .map_err(|err| StorageError::Database(format!("record_paste_usage tx: {err}")))?;
        record_usage_in_transaction(tx, id, target_app_name, now_ms, move_to_top)
    }

    /// Returns None when another writer holds the database, allowing the caller to retry later.
    pub fn try_record_paste_usage(
        &self,
        id: ClipItemId,
        target_app_name: Option<&str>,
        now_ms: i64,
        move_to_top: bool,
    ) -> Result<Option<bool>, StorageError> {
        let mut conn = self.lock_conn()?;
        conn.busy_timeout(Duration::ZERO)
            .map_err(|err| StorageError::Database(format!("set paste busy timeout: {err}")))?;
        let result = match conn.transaction_with_behavior(TransactionBehavior::Immediate) {
            Ok(tx) => {
                record_usage_in_transaction(tx, id, target_app_name, now_ms, move_to_top).map(Some)
            }
            Err(err)
                if matches!(
                    err.sqlite_error_code(),
                    Some(ErrorCode::DatabaseBusy | ErrorCode::DatabaseLocked)
                ) =>
            {
                Ok(None)
            }
            Err(err) => Err(StorageError::Database(format!(
                "record_paste_usage tx: {err}"
            ))),
        };
        conn.busy_timeout(Duration::from_millis(SQLITE_BUSY_TIMEOUT_MS))
            .map_err(|err| StorageError::Database(format!("restore paste busy timeout: {err}")))?;
        result
    }
}

fn record_usage_in_transaction(
    tx: Transaction<'_>,
    id: ClipItemId,
    target_app_name: Option<&str>,
    now_ms: i64,
    move_to_top: bool,
) -> Result<bool, StorageError> {
    let row: Option<(String, Option<i64>)> = tx
        .query_row(
            "SELECT paste_apps_json, pin_order
             FROM clip_items
             WHERE id = ?1 AND lifecycle_state = 'active'",
            params![id.0],
            |r| Ok((r.get(0)?, r.get(1)?)),
        )
        .optional()
        .map_err(|err| StorageError::Database(format!("record_paste_usage lookup: {err}")))?;

    let Some((existing_json, pin_order)) = row else {
        return Err(StorageError::NotFound(id.to_string()));
    };

    let next_apps_json = update_paste_apps_json(&existing_json, target_app_name);
    let should_promote = move_to_top && pin_order.is_none();
    if should_promote {
        let max_other_unpinned: Option<i64> = tx
            .query_row(
                "SELECT updated_at
                 FROM clip_items
                 WHERE lifecycle_state = 'active' AND pin_order IS NULL AND id != ?1
                 ORDER BY updated_at DESC
                 LIMIT 1",
                params![id.0],
                |r| r.get(0),
            )
            .optional()
            .map_err(|err| {
                StorageError::Database(format!("record_paste_usage max unpinned: {err}"))
            })?;
        let promoted_at =
            max_other_unpinned.map_or(now_ms, |max_ts| now_ms.max(max_ts.saturating_add(1)));
        tx.execute(
            "UPDATE clip_items
             SET paste_count = paste_count + 1,
                 last_pasted_at = ?1,
                 paste_apps_json = ?2,
                 updated_at = ?3
             WHERE id = ?4 AND lifecycle_state = 'active'",
            params![now_ms, next_apps_json, promoted_at, id.0],
        )
        .map_err(|err| StorageError::Database(format!("record_paste_usage promote: {err}")))?;
    } else {
        tx.execute(
            "UPDATE clip_items
             SET paste_count = paste_count + 1,
                 last_pasted_at = ?1,
                 paste_apps_json = ?2
             WHERE id = ?3 AND lifecycle_state = 'active'",
            params![now_ms, next_apps_json, id.0],
        )
        .map_err(|err| StorageError::Database(format!("record_paste_usage update: {err}")))?;
    }
    tx.commit()
        .map_err(|err| StorageError::Database(format!("record_paste_usage commit: {err}")))?;
    Ok(should_promote)
}

fn update_paste_apps_json(existing_json: &str, target_app_name: Option<&str>) -> String {
    let mut counts: HashMap<String, u32> = serde_json::from_str(existing_json).unwrap_or_default();
    if let Some(app) = target_app_name.map(str::trim).filter(|s| !s.is_empty()) {
        let key = app.to_ascii_lowercase();
        let entry = counts.entry(key).or_insert(0);
        *entry = entry.saturating_add(1);
    }
    if counts.len() > MAX_TRACKED_PASTE_APPS {
        let mut pairs: Vec<(String, u32)> = counts.into_iter().collect();
        pairs.sort_by(|a, b| b.1.cmp(&a.1).then_with(|| a.0.cmp(&b.0)));
        pairs.truncate(MAX_TRACKED_PASTE_APPS);
        counts = pairs.into_iter().collect();
    }
    serde_json::to_string(&counts).unwrap_or_else(|_| "{}".to_owned())
}
