//! Scheduled local backups: on a daily or weekly schedule, write a portable
//! `.orbit` backup into a folder the user chose (a second drive, a NAS, or a
//! OneDrive/Dropbox folder), read it back to verify it, and keep only the newest
//! N. Only files this feature names (`Orbit-Backup-YYYYMMDD-HHMMSS.orbit`) are
//! ever removed.

use chrono::{DateTime, Duration, Utc};
use serde_json::{json, Value};
use std::path::{Path, PathBuf};

pub(crate) const FILE_PREFIX: &str = "Orbit-Backup-";
pub(crate) const FILE_SUFFIX: &str = ".orbit";

pub(crate) struct Plan {
    pub(crate) folder: PathBuf,
    pub(crate) keep: usize,
}

/// The configured target, whether or not a backup is due yet.
pub(crate) fn configured(settings: &Value) -> Result<Plan, String> {
    let folder = settings["autoBackupFolder"].as_str().unwrap_or("").trim();
    if folder.is_empty() {
        return Err("Choose a folder for automatic backups first.".into());
    }
    let folder = PathBuf::from(folder);
    if !folder.is_absolute() {
        return Err("The automatic backup folder must be a full path.".into());
    }
    let keep = settings["autoBackupKeep"]
        .as_i64()
        .unwrap_or(5)
        .clamp(1, 30) as usize;
    Ok(Plan { folder, keep })
}

/// `Some(plan)` when automatic backups are on, configured and due at `now`.
/// A last-run time in the future (the clock moved back) counts as due. While a
/// game is being played a backup waits, but at most a day beyond its schedule.
pub(crate) fn due(settings: &Value, now: DateTime<Utc>, playing: bool) -> Option<Plan> {
    if settings["autoBackupEnabled"] != true {
        return None;
    }
    let plan = configured(settings).ok()?;
    let mut interval = if settings["autoBackupFrequency"] == "daily" {
        Duration::days(1)
    } else {
        Duration::days(7)
    };
    if playing {
        interval += Duration::days(1);
    }
    let last = settings["autoBackupLastAt"]
        .as_str()
        .and_then(|stamp| DateTime::parse_from_rfc3339(stamp).ok())
        .map(|stamp| stamp.with_timezone(&Utc));
    match last {
        Some(last) if last <= now && now < last + interval => None,
        None if playing => None,
        _ => Some(plan),
    }
}

/// A failure message in the form the settings table accepts.
pub(crate) fn storable_error(error: &str) -> String {
    error
        .chars()
        .map(|c| if c.is_control() { ' ' } else { c })
        .take(500)
        .collect()
}

pub(crate) fn file_name(now: DateTime<Utc>) -> String {
    format!("{FILE_PREFIX}{}{FILE_SUFFIX}", now.format("%Y%m%d-%H%M%S"))
}

fn is_backup_name(name: &str) -> bool {
    let Some(stamp) = name
        .strip_prefix(FILE_PREFIX)
        .and_then(|rest| rest.strip_suffix(FILE_SUFFIX))
    else {
        return false;
    };
    stamp.len() == 15
        && stamp
            .char_indices()
            .all(|(i, c)| if i == 8 { c == '-' } else { c.is_ascii_digit() })
}

/// Delete the oldest scheduled backups beyond `keep`. Names sort by timestamp;
/// other files, folders and links in the folder are never touched. A copy that
/// cannot be removed (for example, one a sync client holds open) is left for the
/// next run and does not stop the others; the first such error is returned too.
pub(crate) fn rotate(folder: &Path, keep: usize) -> Result<(Vec<PathBuf>, Option<String>), String> {
    let mut backups = std::fs::read_dir(folder)
        .map_err(|e| format!("Cannot read the automatic backup folder: {e}"))?
        .flatten()
        .filter(|entry| entry.file_type().is_ok_and(|t| t.is_file()))
        .filter(|entry| is_backup_name(&entry.file_name().to_string_lossy()))
        .map(|entry| entry.path())
        .collect::<Vec<_>>();
    backups.sort();
    backups.reverse();
    let mut removed = Vec::new();
    let mut problem = None;
    for old in backups.into_iter().skip(keep.max(1)) {
        match std::fs::remove_file(&old) {
            Ok(()) => removed.push(old),
            Err(e) => {
                problem.get_or_insert(format!("Cannot remove old backup {}: {e}", old.display()));
            }
        }
    }
    Ok((removed, problem))
}

/// Write `payload` as a portable backup into the plan's folder: to a partial
/// file first, verified by reading it back, then renamed into place, then
/// rotated. A failed write never replaces or removes an existing backup, and a
/// failed rotation is a `warning`: the new backup itself is saved.
pub(crate) fn run(
    payload: &Value,
    artwork_dir: &Path,
    plan: &Plan,
    now: DateTime<Utc>,
) -> Result<Value, String> {
    if !plan.folder.is_dir() {
        return Err(format!(
            "The automatic backup folder is not available: {}",
            plan.folder.display()
        ));
    }
    let name = file_name(now);
    let target = plan.folder.join(&name);
    let partial = plan.folder.join(format!("{name}.partial"));
    let expected = payload["games"].as_array().map_or(0, Vec::len);
    let written = crate::backup::export_backup(payload, artwork_dir, &partial)
        .and_then(|_| crate::backup::verify_portable_backup(&partial, expected))
        .and_then(|()| std::fs::rename(&partial, &target).map_err(|e| e.to_string()));
    if let Err(error) = written {
        let _ = std::fs::remove_file(&partial);
        return Err(format!("Automatic backup failed: {error}"));
    }
    let (removed, warning) =
        rotate(&plan.folder, plan.keep).unwrap_or_else(|error| (Vec::new(), Some(error)));
    Ok(json!({"path": target, "games": expected, "removed": removed.len(), "warning": warning}))
}

#[cfg(test)]
mod tests {
    use super::*;
    use chrono::TimeZone;

    fn at(day: u32, hour: u32) -> DateTime<Utc> {
        Utc.with_ymd_and_hms(2026, 12, day, hour, 0, 0).unwrap()
    }

    #[test]
    fn backups_are_due_by_frequency_and_only_when_enabled_and_configured() {
        let folder = std::env::temp_dir().to_string_lossy().into_owned();
        let mut settings = json!({
            "autoBackupEnabled": true, "autoBackupFolder": folder,
            "autoBackupFrequency": "daily", "autoBackupKeep": 3, "autoBackupLastAt": ""
        });
        assert!(due(&settings, at(4, 12), false).is_some(), "never run: due");
        settings["autoBackupLastAt"] = json!(at(4, 12).to_rfc3339());
        assert!(
            due(&settings, at(5, 11), false).is_none(),
            "23 hours later: not yet"
        );
        assert!(
            due(&settings, at(5, 12), false).is_some(),
            "a day later: due"
        );
        settings["autoBackupFrequency"] = json!("weekly");
        assert!(
            due(&settings, at(10, 12), false).is_none(),
            "six days later: not weekly-due"
        );
        assert!(
            due(&settings, at(11, 12), false).is_some(),
            "seven days later: due"
        );
        assert!(
            due(&settings, at(3, 12), false).is_some(),
            "a last run in the future is due"
        );
        assert!(
            due(&settings, at(11, 12), true).is_none(),
            "due, but a game is being played: wait"
        );
        assert!(
            due(&settings, at(12, 12), true).is_some(),
            "a day overdue: no longer waits for the game"
        );
        settings["autoBackupLastAt"] = json!("");
        assert!(
            due(&settings, at(20, 12), true).is_none(),
            "the first backup waits for the game too"
        );
        settings["autoBackupEnabled"] = json!(false);
        assert!(
            due(&settings, at(20, 12), false).is_none(),
            "off means never"
        );
        settings["autoBackupEnabled"] = json!(true);
        settings["autoBackupFolder"] = json!("relative\\folder");
        assert!(
            due(&settings, at(20, 12), false).is_none(),
            "a relative folder is not configured"
        );
        assert_eq!(file_name(at(4, 9)), "Orbit-Backup-20261204-090000.orbit");
    }

    #[test]
    fn rotation_keeps_the_newest_and_never_touches_other_files() {
        let folder = std::env::temp_dir().join(format!("orbit-rotate-{}", uuid::Uuid::new_v4()));
        std::fs::create_dir_all(&folder).unwrap();
        for day in 1..=5 {
            std::fs::write(folder.join(file_name(at(day, 8))), b"backup").unwrap();
        }
        for other in [
            "Orbit-Backup-notes.orbit",
            "My library.orbit",
            "Orbit-Backup-20261201-080000.orbit.partial",
        ] {
            std::fs::write(folder.join(other), b"keep").unwrap();
        }
        std::fs::create_dir(folder.join("Orbit-Backup-20261130-080000.orbit")).unwrap();
        let (removed, problem) = rotate(&folder, 3).unwrap();
        assert!(problem.is_none());
        assert_eq!(removed.len(), 2);
        let mut left = std::fs::read_dir(&folder)
            .unwrap()
            .flatten()
            .map(|e| e.file_name().to_string_lossy().into_owned())
            .collect::<Vec<_>>();
        left.sort();
        assert_eq!(
            left,
            [
                "My library.orbit",
                "Orbit-Backup-20261130-080000.orbit",
                "Orbit-Backup-20261201-080000.orbit.partial",
                "Orbit-Backup-20261203-080000.orbit",
                "Orbit-Backup-20261204-080000.orbit",
                "Orbit-Backup-20261205-080000.orbit",
                "Orbit-Backup-notes.orbit",
            ]
        );
        let _ = std::fs::remove_dir_all(&folder);
    }

    #[test]
    fn a_run_writes_a_verified_backup_and_a_missing_folder_fails_cleanly() {
        let root = std::env::temp_dir().join(format!("orbit-autobackup-{}", uuid::Uuid::new_v4()));
        let artwork = root.join("artwork");
        let target = root.join("backups");
        std::fs::create_dir_all(&artwork).unwrap();
        std::fs::create_dir_all(&target).unwrap();
        let mut db = crate::database::LibraryDatabase::open(root.join("library.sqlite")).unwrap();
        db.upsert(&json!({"name": "Backed Up", "source": "manual", "executable": r"C:\Games\BackedUp.exe"}))
            .unwrap();
        let payload = db.export_json().unwrap();
        let plan = Plan {
            folder: target.clone(),
            keep: 2,
        };
        let result = run(&payload, &artwork, &plan, at(4, 10)).unwrap();
        assert_eq!(result["games"], 1);
        let written = target.join(file_name(at(4, 10)));
        assert!(written.is_file());
        crate::backup::verify_portable_backup(&written, 1).unwrap();
        assert!(!target
            .join(format!("{}.partial", file_name(at(4, 10))))
            .exists());
        run(&payload, &artwork, &plan, at(5, 10)).unwrap();
        let third = run(&payload, &artwork, &plan, at(6, 10)).unwrap();
        assert_eq!(third["removed"], 1, "only the newest two are kept");
        let missing = Plan {
            folder: root.join("not-there"),
            keep: 2,
        };
        assert!(run(&payload, &artwork, &missing, at(7, 10)).is_err());
        drop(db);
        let _ = std::fs::remove_dir_all(&root);
    }

    // Windows only: an open handle without delete sharing is how a sync client
    // or antivirus blocks removal there; Linux allows removing open files.
    #[test]
    fn a_backup_during_a_play_session_saves_everything_but_that_session() {
        let root = std::env::temp_dir().join(format!("orbit-playing-{}", uuid::Uuid::new_v4()));
        let (artwork, target) = (root.join("artwork"), root.join("backups"));
        std::fs::create_dir_all(&artwork).unwrap();
        std::fs::create_dir_all(&target).unwrap();
        let mut db = crate::database::LibraryDatabase::open(root.join("library.sqlite")).unwrap();
        let game = db.upsert(&json!({"name": "Played now"})).unwrap()["game"].clone();
        let id = game["id"].as_str().unwrap();
        let finished = db.start_session(id).unwrap();
        db.finish_session(&finished, 0).unwrap();
        db.start_session(id).unwrap();
        assert!(
            db.export_json().is_err(),
            "a manual export stays all-or-nothing"
        );
        let payload = db.export_finished_json().unwrap();
        let sessions = payload["sessions"].as_array().unwrap();
        assert_eq!(sessions.len(), 1);
        assert_eq!(sessions[0]["id"], finished.as_str());
        let plan = Plan {
            folder: target.clone(),
            keep: 3,
        };
        run(&payload, &artwork, &plan, at(4, 8)).unwrap();
        assert!(target.join(file_name(at(4, 8))).is_file());
        drop(db);
        let _ = std::fs::remove_dir_all(&root);
    }

    #[cfg(windows)]
    #[test]
    fn a_locked_old_backup_does_not_fail_the_new_one() {
        use std::os::windows::fs::OpenOptionsExt;
        let root = std::env::temp_dir().join(format!("orbit-locked-{}", uuid::Uuid::new_v4()));
        let (artwork, target) = (root.join("artwork"), root.join("backups"));
        std::fs::create_dir_all(&artwork).unwrap();
        std::fs::create_dir_all(&target).unwrap();
        for day in 1..=3 {
            std::fs::write(target.join(file_name(at(day, 8))), b"backup").unwrap();
        }
        let locked = target.join(file_name(at(3, 8)));
        let handle = std::fs::OpenOptions::new()
            .read(true)
            .share_mode(1)
            .open(&locked)
            .unwrap();
        let db = crate::database::LibraryDatabase::open(root.join("library.sqlite")).unwrap();
        let payload = db.export_json().unwrap();
        let plan = Plan {
            folder: target.clone(),
            keep: 1,
        };
        let result = run(&payload, &artwork, &plan, at(4, 8)).unwrap();
        assert_eq!(result["removed"], 2, "the other old copies still go");
        assert!(result["warning"]
            .as_str()
            .unwrap()
            .contains("Cannot remove old backup"));
        assert!(target.join(file_name(at(4, 8))).is_file());
        drop(handle);
        let next = run(&payload, &artwork, &plan, at(5, 8)).unwrap();
        assert_eq!(next["removed"], 2, "and the locked one goes next time");
        assert!(next["warning"].is_null());
        drop(db);
        let _ = std::fs::remove_dir_all(&root);
    }
}
