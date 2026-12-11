use crate::commands::{AppInfoState, DatabaseState};
use rusqlite::Connection;
use serde::Deserialize;
use std::{
    path::Path,
    time::{SystemTime, UNIX_EPOCH},
};
use tauri::State;

#[derive(Deserialize)]
pub(crate) struct Choice {
    pub(crate) winner: i64,
    pub(crate) loser: i64,
    #[serde(default)]
    tie: bool,
}

#[tauri::command(async)]
pub(crate) fn available_ab_photos(paths: Vec<String>) -> Vec<bool> {
    paths.iter().map(|path| Path::new(path).is_file()).collect()
}

#[tauri::command(async)]
pub(crate) fn record_ab_choices(
    info: State<'_, AppInfoState>,
    db: State<'_, DatabaseState>,
    session: String,
    pairs: Vec<Choice>,
) -> Result<(), String> {
    if info.0.readonly {
        return Err("Katalóg je otvorený iba na čítanie.".into());
    }
    let timestamp = SystemTime::now().duration_since(UNIX_EPOCH).map_err(|e| e.to_string())?.as_secs() as i64;
    let mut conn = db.0.lock().map_err(|_| "Nepodarilo sa zamknúť katalóg.")?;
    insert_choices(&mut conn, &session, &pairs, timestamp).map_err(|e| e.to_string())
}

pub(crate) fn insert_choices(
    conn: &mut Connection,
    session: &str,
    pairs: &[Choice],
    timestamp: i64,
) -> rusqlite::Result<()> {
    let tx = conn.transaction_with_behavior(rusqlite::TransactionBehavior::Immediate)?;
    // A retry after a lost response replaces the same session, preserving decision order.
    tx.execute("DELETE FROM ab_choices WHERE session=?1", [session])?;
    {
        let mut insert = tx.prepare(
            "INSERT INTO ab_choices(session,winner_asset_id,loser_asset_id,created_at,tie) VALUES(?1,?2,?3,?4,?5)",
        )?;
        for pair in pairs {
            insert.execute((session, pair.winner, pair.loser, timestamp, pair.tie))?;
        }
    }
    tx.commit()
}
