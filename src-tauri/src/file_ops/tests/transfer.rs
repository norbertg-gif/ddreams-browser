#[test]
fn move_warning_counts_only_uncategorized_photos_that_would_move() {
    let root = temp();
    let (_disk, manager) = set_up(&root, None);
    seed_asset_path(&manager.db, &root);
    let formats = crate::formats::FormatTable::load_selected(None);
    let source = root.join("src");
    let destination = root.join("dst");
    let count = |target: &Path, policy| {
        manager
            .uncategorized_photos_for_move(&[1, 1], target.to_str().unwrap(), policy, &formats)
            .unwrap()
    };

    assert_eq!(count(&destination, ConflictPolicy::Cancel), 0);
    manager
        .db
        .lock()
        .unwrap()
        .execute("DELETE FROM asset_categories WHERE asset_id=1", [])
        .unwrap();
    assert_eq!(count(&destination, ConflictPolicy::Cancel), 1);
    assert_eq!(count(&source, ConflictPolicy::Cancel), 0);
    fs::write(destination.join("a.jpg"), b"conflict").unwrap();
    assert_eq!(count(&destination, ConflictPolicy::Skip), 0);
    assert_eq!(count(&destination, ConflictPolicy::KeepBoth), 1);
    fs::remove_dir_all(root).unwrap();
}

#[test]
fn moving_or_copying_into_same_folder_is_a_noop() {
    let root = temp();
    let (disk, base_manager) = set_up(&root, None);
    let db = base_manager.db.clone();
    seed_asset_path(&db, &root);
    let manager = FileManager::with_fs(
        db.clone(),
        ListingService::new(db.clone(), crate::formats::FormatTable::load_selected(None)),
        base_manager.writer.clone(),
        false,
        disk,
    );
    let source = root.join("src/a.jpg");
    for copy in [false, true] {
        let result = manager
            .run_copy_move(
                &[1],
                root.join("src").to_str().unwrap(),
                ConflictPolicy::Cancel,
                copy,
                &mut |_, _| {},
            )
            .unwrap();
        assert_eq!(result.summary, "Súbory už sú v tomto priečinku");
        assert_eq!(result.changed_count, 0);
        assert!(source.exists());
    }
    assert_eq!(
        db.lock()
            .unwrap()
            .query_row("SELECT count(*) FROM ddreams_changes", [], |row| row.get::<_, i64>(0))
            .unwrap(),
        0
    );
    let _ = fs::remove_dir_all(root);
}

#[test]
fn cross_volume_copy_accepts_two_second_mtime_rounding_but_checks_source_exactly() {
    let root = temp();
    let (disk, _manager) = set_up(&root, Some(false));
    disk.copied_mtime_offset.store(-2, Ordering::SeqCst);
    let source = root.join("src").join("a.jpg");
    let target = root.join("dst").join("a.jpg");
    copy_then_remove(disk.as_ref(), &source, &target).unwrap();
    assert!(!source.exists());
    assert_eq!(fs::read(&target).unwrap(), b"abc");
    fs::remove_file(&target).unwrap();
    fs::write(&source, b"abc").unwrap();
    disk.copied_mtime_offset.store(3, Ordering::SeqCst);
    assert!(copy_then_remove(disk.as_ref(), &source, &target).is_err());
    assert!(source.exists());
    assert!(!target.exists());
    let _ = fs::remove_dir_all(root);
}

#[test]
fn same_volume_move_updates_catalogue_and_moves_sidecar() {
    let root = temp();
    let (disk, manager) = set_up(&root, None);
    let src = root.join("src/a.jpg");
    fs::write(root.join("src/a.xmp"), b"side").unwrap();
    let db = manager.db.clone();
    seed_asset_path(&db, &root);
    let listed = ListingService::new(db.clone(), crate::formats::FormatTable::load_selected(None));
    let manager = FileManager::with_fs(db.clone(), listed, manager.writer.clone(), false, disk);
    let result = manager
        .move_files(
            &[1],
            root.join("dst").to_str().unwrap(),
            ConflictPolicy::Cancel,
            |_, _| {},
        )
        .unwrap();
    assert_eq!(result.changed_count, 1);
    assert!(!src.exists());
    assert!(root.join("dst/a.xmp").exists());
    assert_eq!(
        db.lock()
            .unwrap()
            .query_row("SELECT path||':'||rating FROM assets WHERE id=1", [], |r| r
                .get::<_, String>(0))
            .unwrap(),
        format!("{}:4", root.join("dst").join("a.jpg").display())
    );
    let _ = fs::remove_dir_all(root);
}

#[test]
fn copy_duplicates_metadata_and_relations() {
    let root = temp();
    let (disk, mut manager) = set_up(&root, None);
    let db = manager.db.clone();
    seed_asset_path(&db, &root);
    let listing = ListingService::new(db.clone(), crate::formats::FormatTable::load_selected(None));
    manager = FileManager::with_fs(db.clone(), listing, manager.writer.clone(), false, disk.clone());
    let result = manager
        .copy_files(
            &[1],
            root.join("dst").to_str().unwrap(),
            ConflictPolicy::Cancel,
            |_, _| {},
        )
        .unwrap();
    let id = result.remapped_ids[0].new_id;
    {
        let c = db.lock().unwrap();
        assert_eq!(
            c.query_row("SELECT rating||':'||caption FROM assets WHERE id=?1", [id], |r| r
                .get::<_, String>(0))
                .unwrap(),
            "4:cap"
        );
        assert_eq!(
            c.query_row("SELECT count(*) FROM asset_categories WHERE asset_id=?1", [id], |r| r
                .get::<_, i64>(
                0
            ))
            .unwrap(),
            1
        );
        assert_eq!(
            c.query_row("SELECT count(*) FROM asset_keywords WHERE asset_id=?1", [id], |r| r
                .get::<_, i64>(0))
                .unwrap(),
            1
        );
    }
    let _ = fs::remove_dir_all(root);
}

#[test]
fn conflicts_skip_keep_both_and_overwrite_refusal() {
    let root = temp();
    let (disk, mut manager) = set_up(&root, None);
    fs::write(root.join("dst/a.jpg"), b"existing").unwrap();
    let db = manager.db.clone();
    seed_asset_path(&db, &root);
    manager = FileManager::with_fs(
        db.clone(),
        ListingService::new(db.clone(), crate::formats::FormatTable::load_selected(None)),
        manager.writer.clone(),
        false,
        disk,
    );
    assert_eq!(
        manager
            .preview_conflicts(&[1], root.join("dst").to_str().unwrap(), None)
            .unwrap(),
        1
    );
    let skip = manager
        .copy_files(
            &[1],
            root.join("dst").to_str().unwrap(),
            ConflictPolicy::Skip,
            |_, _| {},
        )
        .unwrap();
    assert_eq!(skip.skipped_count, 1);
    assert_eq!(fs::read(root.join("dst/a.jpg")).unwrap(), b"existing");
    manager
        .copy_files(
            &[1],
            root.join("dst").to_str().unwrap(),
            ConflictPolicy::KeepBoth,
            |_, _| {},
        )
        .unwrap();
    assert_eq!(fs::read(root.join("dst/a (2).jpg")).unwrap(), b"abc");
    let _ = fs::remove_dir_all(root);
}

#[test]
fn overwrite_move_recycles_target_and_both_sidecars_and_replaces_catalog_row() {
    let root = temp();
    let (disk, manager) = set_up(&root, None);
    let target = root.join("dst");
    seed_overwrite(&manager, &root, &target);
    fs::write(root.join("src/a.xmp"), b"incoming xmp").unwrap();

    let result = manager.move_files(&[1], target.to_str().unwrap(), ConflictPolicy::Overwrite, |_, _| {}).unwrap();
    assert_eq!((result.changed_count, result.skipped_count), (1, 0));
    assert!(result.summary.contains("Prepísané: 1, originály sú v Koši"));
    assert!(!root.join("src/a.jpg").exists());
    assert_eq!(fs::read(target.join("a.jpg")).unwrap(), b"abc");
    assert_eq!(fs::read(target.join("a.xmp")).unwrap(), b"incoming xmp");
    assert!(!target.join("a.jpg.xmp").exists());
    assert_recycled_overwrite(&disk, &target);
    assert_overwrite_catalog(&manager, &target, 1, "overwrite_move_files");
    let _ = fs::remove_dir_all(root);
}

#[test]
fn overwrite_copy_keeps_source_and_allocates_a_new_catalog_id() {
    let root = temp();
    let (disk, manager) = set_up(&root, None);
    let target = root.join("dst");
    seed_overwrite(&manager, &root, &target);

    let result = manager.copy_files(&[1], target.to_str().unwrap(), ConflictPolicy::Overwrite, |_, _| {}).unwrap();
    assert_eq!(result.changed_count, 1);
    let id = result.remapped_ids[0].new_id;
    assert!(id > 2);
    assert_eq!(fs::read(root.join("src/a.jpg")).unwrap(), b"abc");
    assert_eq!(fs::read(target.join("a.jpg")).unwrap(), b"abc");
    assert_recycled_overwrite(&disk, &target);
    assert_overwrite_catalog(&manager, &target, id, "overwrite_copy_files");
    let _ = fs::remove_dir_all(root);
}

#[test]
fn overwrite_skips_conflicts_without_bin_and_copies_free_names() {
    let root = temp();
    let (disk, manager) = set_up(&root, None);
    let target = root.join("nobin");
    fs::create_dir(&target).unwrap();
    seed_overwrite(&manager, &root, &target);
    let free = root.join("src/b.jpg");
    fs::write(&free, b"free").unwrap();
    manager.db.lock().unwrap().execute(
        "INSERT INTO assets (id,folder_id,name,ext,ext_lower,is_listed,path) VALUES (3,2,'b.jpg','jpg','jpg',1,?1)",
        [free.to_string_lossy()],
    ).unwrap();

    let result = manager.copy_files(&[1, 3], target.to_str().unwrap(), ConflictPolicy::Overwrite, |_, _| {}).unwrap();
    assert_eq!((result.changed_count, result.skipped_count), (1, 1));
    assert!(result.summary.contains("Na disku bez Koša sa neprepisuje (1)"));
    assert_eq!(fs::read(target.join("a.jpg")).unwrap(), b"original");
    assert_eq!(fs::read(target.join("a.xmp")).unwrap(), b"original xmp");
    assert_eq!(fs::read(target.join("b.jpg")).unwrap(), b"free");
    assert_eq!(fs::read_dir(&disk.recycle).unwrap().count(), 0);
    let _ = fs::remove_dir_all(root);
}

#[test]
fn overwrite_move_failure_and_history_failure_restore_both_sides() {
    for fail_catalog in [false, true] {
        let root = temp();
        let (disk, manager) = set_up(&root, None);
        let target = root.join("dst");
        seed_overwrite(&manager, &root, &target);
        fs::write(root.join("src/a.xmp"), b"incoming xmp").unwrap();
        if fail_catalog {
            fail_history(&manager.db);
        } else {
            // Three recycled originals, one successful move, then a failing XMP move.
            disk.fail_move.store(4, Ordering::SeqCst);
        }

        assert!(manager.move_files(&[1], target.to_str().unwrap(), ConflictPolicy::Overwrite, |_, _| {}).is_err());
        assert_eq!(fs::read(root.join("src/a.jpg")).unwrap(), b"abc");
        assert_eq!(fs::read(root.join("src/a.xmp")).unwrap(), b"incoming xmp");
        assert_eq!(fs::read(target.join("a.jpg")).unwrap(), b"original");
        assert_eq!(fs::read(target.join("a.xmp")).unwrap(), b"original xmp");
        assert_eq!(fs::read(target.join("a.jpg.xmp")).unwrap(), b"original full xmp");
        assert_eq!(fs::read_dir(&disk.recycle).unwrap().count(), 0);
        let db = manager.db.lock().unwrap();
        let old_path: String = db.query_row("SELECT path FROM assets WHERE id=2", [], |row| row.get(0)).unwrap();
        assert_eq!(Path::new(&old_path), target.join("a.jpg"));
        assert_eq!(db.query_row("SELECT count(*) FROM ddreams_changes", [], |row| row.get::<_, i64>(0)).unwrap(), 0);
        let _ = fs::remove_dir_all(root);
    }
}

#[test]
fn overwrite_restores_already_recycled_files_if_bin_refuses_a_sidecar() {
    let root = temp();
    let (disk, manager) = set_up(&root, None);
    let target = root.join("dst");
    seed_overwrite(&manager, &root, &target);
    disk.late_no_bin.lock().unwrap().insert(target.join("a.xmp"));
    let result = manager.copy_files(&[1], target.to_str().unwrap(), ConflictPolicy::Overwrite, |_, _| {}).unwrap();
    assert_eq!((result.changed_count, result.skipped_count), (0, 1));
    assert!(result.summary.contains("Na disku bez Koša sa neprepisuje (1)"));
    assert_eq!(fs::read(target.join("a.jpg")).unwrap(), b"original");
    assert_eq!(fs::read(target.join("a.xmp")).unwrap(), b"original xmp");
    assert_eq!(fs::read_dir(&disk.recycle).unwrap().count(), 0);
    let _ = fs::remove_dir_all(root);
}

#[test]
fn overwrite_cross_volume_verification_failure_removes_copy_and_restores_original() {
    let root = temp();
    let (disk, manager) = set_up(&root, Some(false));
    let target = root.join("dst");
    seed_overwrite(&manager, &root, &target);
    disk.failed_metadata.lock().unwrap().insert(target.join("a.jpg"));
    let error = manager.move_files(&[1], target.to_str().unwrap(), ConflictPolicy::Overwrite, |_, _| {}).unwrap_err();
    assert!(error.contains("simulated metadata failure"));
    assert_eq!(fs::read(root.join("src/a.jpg")).unwrap(), b"abc");
    assert_eq!(fs::read(target.join("a.jpg")).unwrap(), b"original");
    assert_eq!(fs::read(target.join("a.xmp")).unwrap(), b"original xmp");
    assert_eq!(fs::read_dir(&disk.recycle).unwrap().count(), 0);
    let _ = fs::remove_dir_all(root);
}

#[test]
fn overwrite_skips_same_canonical_file_and_shared_target_xmp() {
    let root = temp();
    let (disk, manager) = set_up(&root, None);
    let target = root.join("dst");
    seed_overwrite(&manager, &root, &target);
    fs::write(target.join("a.nef"), b"other photo").unwrap();
    for destination in [root.join("dst/../src"), target.clone()] {
        let result = manager.copy_files(&[1], destination.to_str().unwrap(), ConflictPolicy::Overwrite, |_, _| {}).unwrap();
        assert_eq!((result.changed_count, result.skipped_count), (0, 1));
    }
    assert_eq!(fs::read(root.join("src/a.jpg")).unwrap(), b"abc");
    assert_eq!(fs::read(target.join("a.jpg")).unwrap(), b"original");
    assert_eq!(fs::read(target.join("a.xmp")).unwrap(), b"original xmp");
    assert_eq!(fs::read_dir(&disk.recycle).unwrap().count(), 0);
    let _ = fs::remove_dir_all(root);
}

fn seed_overwrite(manager: &FileManager, root: &Path, target: &Path) {
    seed_asset_path(&manager.db, root);
    fs::write(target.join("a.jpg"), b"original").unwrap();
    fs::write(target.join("a.xmp"), b"original xmp").unwrap();
    fs::write(target.join("a.jpg.xmp"), b"original full xmp").unwrap();
    let db = manager.db.lock().unwrap();
    db.execute(
        "INSERT INTO assets (id,folder_id,name,ext,ext_lower,is_listed,path) VALUES (2,3,'a.jpg','jpg','jpg',1,?1)",
        [target.join("a.jpg").to_string_lossy()],
    ).unwrap();
    db.execute("INSERT INTO asset_categories VALUES(2,1)", []).unwrap();
    db.execute("INSERT INTO asset_keywords VALUES(2,1)", []).unwrap();
}

fn assert_recycled_overwrite(disk: &TestFs, target: &Path) {
    for (name, bytes) in [
        ("a.jpg", b"original".as_slice()),
        ("a.xmp", b"original xmp".as_slice()),
        ("a.jpg.xmp", b"original full xmp".as_slice()),
    ] {
        assert_eq!(fs::read(disk.recycled_item(&target.join(name)).unwrap()).unwrap(), bytes);
    }
}

fn assert_overwrite_catalog(manager: &FileManager, target: &Path, new_id: i64, action: &str) {
    let db = manager.db.lock().unwrap();
    let ids = db.prepare("SELECT id FROM assets WHERE path=?1").unwrap()
        .query_map([target.join("a.jpg").to_string_lossy()], |row| row.get::<_, i64>(0)).unwrap()
        .collect::<rusqlite::Result<Vec<_>>>().unwrap();
    assert_eq!(ids, vec![new_id]);
    for (table, column) in [("assets", "id"), ("asset_categories", "asset_id"), ("asset_keywords", "asset_id")] {
        assert_eq!(db.query_row(&format!("SELECT count(*) FROM {table} WHERE {column}=2"), [],
            |row| row.get::<_, i64>(0)).unwrap(), 0);
    }
    let history = db.query_row("SELECT action,summary FROM ddreams_changes", [], |row| {
        Ok((row.get::<_, String>(0)?, row.get::<_, String>(1)?))
    }).unwrap();
    assert_eq!(history.0, action);
    assert!(history.1.contains("nedá vrátiť späť"));
    assert_eq!(db.query_row("SELECT count(*) FROM ddreams_changes", [], |row| row.get::<_, i64>(0)).unwrap(), 1);
}

#[test]
fn conflict_details_pair_disk_files_and_limit_results() {
    let root = temp();
    let (_, manager) = set_up(&root, None);
    seed_asset_path(&manager.db, &root);
    let target = root.join("dst");
    fs::write(target.join("a.jpg"), b"existing").unwrap();
    let png = image::RgbImage::new(220, 110);
    for id in 2u8..=10 {
        let name = format!("{id}.png");
        let source_path = root.join("src").join(&name);
        fs::write(&source_path, vec![b'a'; usize::from(id)]).unwrap();
        png.save(target.join(&name)).unwrap();
        manager.db.lock().unwrap().execute(
            "INSERT INTO assets (id,folder_id,name,ext,ext_lower,is_listed,path) VALUES (?1,2,?2,'png','png',1,?3)",
            rusqlite::params![id, name, source_path.to_string_lossy()],
        ).unwrap();
    }

    let ids = (1..=10).collect::<Vec<_>>();
    let details = manager.file_conflict_details(&ids, target.to_str().unwrap()).unwrap();
    assert_eq!(details.count, manager.preview_conflicts(&ids, target.to_str().unwrap(), None).unwrap());
    assert_eq!(details.count, 10);
    assert_eq!(details.pairs.len(), 8);
    let first = &details.pairs[0];
    assert_eq!(Path::new(&first.source_path), root.join("src/a.jpg"));
    assert_eq!(Path::new(&first.target_path), target.join("a.jpg"));
    assert_eq!((first.source_size, first.target_size), (Some(3), Some(8)));
    assert_eq!(
        first.target_modified,
        Some(crate::listing::system_time_iso(fs::metadata(target.join("a.jpg")).unwrap().modified().unwrap()))
    );
    let second = &details.pairs[1];
    assert_eq!(second.target_size, Some(fs::metadata(target.join("2.png")).unwrap().len()));
    let preview = second.target_preview.as_ref().unwrap();
    assert_eq!((preview.width, preview.height), (220, 110));
    assert!(preview.thumbnail.as_deref().unwrap().starts_with("data:image/jpeg;base64,"));
    assert!(first.target_preview.is_none());
    assert!(manager.file_conflict_details(&ids, root.join("src").to_str().unwrap()).unwrap().pairs.is_empty());
    let _ = fs::remove_dir_all(root);
}

#[test]
fn conflict_details_show_the_sidecar_when_the_main_name_is_free() {
    let root = temp();
    let (_, manager) = set_up(&root, None);
    seed_asset_path(&manager.db, &root);
    fs::write(root.join("src/a.xmp"), b"xmp").unwrap();
    let target = root.join("dst");
    fs::write(target.join("a.xmp"), b"existing xmp").unwrap();

    let details = manager.file_conflict_details(&[1], target.to_str().unwrap()).unwrap();
    assert_eq!(details.count, 1);
    assert_eq!(Path::new(&details.pairs[0].target_path), target.join("a.xmp"));
    assert_eq!(Path::new(&details.pairs[0].source_path), root.join("src/a.xmp"));
    let _ = fs::remove_dir_all(root);
}

#[test]
fn cross_volume_switch_and_uncatalogued_move_are_testable() {
    let root = temp();
    let (disk, manager) = set_up(&root, Some(false));
    let listed = ListingService::new(manager.db.clone(), crate::formats::FormatTable::load_selected(None));
    let _ = listed;
    let mut m = manager;
    let source = root.join("src/a.jpg");
    let asset = crate::db::Asset {
        id: -10_000_000,
        folder_id: None,
        name: "a.jpg".into(),
        ext: "jpg".into(),
        size: Some(3.0),
        width: None,
        height: None,
        bpp: None,
        caption: None,
        notes: None,
        author: None,
        rating: None,
        tagged: None,
        label: None,
        file_modified: None,
        exif_date: None,
        acdsee_date: None,
        md_dirty: None,
        is_orphan: None,
        path: Some(source.to_string_lossy().to_string()),
        is_directory: false,
        offline: false,
        missing: false,
        has_categories: false,
        has_keywords: false,
        display_categories: None,
        display_keywords: None,
        quarantined_at: None,
        edit_pending_since: None,
    };
    m.listing.insert_test_asset(asset);
    m.move_files(
        &[-10_000_000],
        root.join("dst").to_str().unwrap(),
        ConflictPolicy::Cancel,
        |_, _| {},
    )
    .unwrap();
    assert!(!source.exists());
    assert!(root.join("dst/a.jpg").exists());
    assert_eq!(
        m.db.lock()
            .unwrap()
            .query_row("SELECT count(*) FROM assets WHERE path LIKE '%a.jpg'", [], |r| r
                .get::<_, i64>(0))
            .unwrap(),
        1
    );
    let _ = fs::remove_dir_all(root);
}

#[test]
fn simulated_mid_batch_failure_rolls_back_and_readonly_refuses() {
    let root = temp();
    let (disk, manager) = set_up(&root, Some(true));
    fs::write(root.join("src/a.xmp"), b"side").unwrap();
    seed_asset_path(&manager.db, &root);
    disk.fail_move.store(1, Ordering::SeqCst);
    let error = manager
        .move_files(
            &[1],
            root.join("dst").to_str().unwrap(),
            ConflictPolicy::Cancel,
            |_, _| {},
        )
        .unwrap_err();
    assert!(error.contains("simulated failure"));
    assert!(root.join("src/a.jpg").exists());
    assert!(root.join("src/a.xmp").exists());
    assert!(!root.join("dst/a.jpg").exists());
    assert_eq!(
        manager
            .db
            .lock()
            .unwrap()
            .query_row("SELECT path FROM assets WHERE id=1", [], |r| r.get::<_, String>(0))
            .unwrap(),
        root.join("src/a.jpg").to_string_lossy()
    );
    let ro = FileManager::with_fs(
        manager.db.clone(),
        manager.listing.clone(),
        manager.writer.clone(),
        true,
        disk,
    );
    assert!(
        ro.move_files(
            &[1],
            root.join("dst").to_str().unwrap(),
            ConflictPolicy::Cancel,
            |_, _| {}
        )
        .unwrap_err()
        .contains("iba na čítanie")
    );
    let _ = fs::remove_dir_all(root);
}

#[test]
fn failed_catalogue_write_rolls_back_file_copy_and_recycle() {
    let root = temp();
    let (disk, base) = set_up(&root, None);
    let db = base.db.clone();
    seed_asset_path(&db, &root);
    let source = root.join("src/a.jpg");
    let sidecar = root.join("src/a.xmp");
    fs::write(&sidecar, b"synthetic sidecar").unwrap();
    db.lock()
        .unwrap()
        .execute_batch(
            "CREATE TRIGGER fail_history BEFORE INSERT ON ddreams_changes
             BEGIN SELECT RAISE(ABORT,'simulated catalogue failure'); END;",
        )
        .unwrap();
    let manager = FileManager::with_fs(
        db.clone(),
        base.listing.clone(),
        base.writer.clone(),
        false,
        disk.clone(),
    );

    let target = root.join("dst");
    assert!(
        manager
            .copy_files(&[1], target.to_str().unwrap(), ConflictPolicy::Cancel, |_, _| {})
            .unwrap_err()
            .contains("simulated catalogue failure")
    );
    assert!(!target.join("a.jpg").exists());
    assert!(!target.join("a.xmp").exists());
    assert!(
        manager
            .delete_files(&[1], false, &[], &mut Vec::new())
            .unwrap_err()
            .contains("simulated catalogue failure")
    );
    assert_eq!(fs::read(&source).unwrap(), b"abc");
    assert_eq!(fs::read(&sidecar).unwrap(), b"synthetic sidecar");
    assert!(disk.recycled_item(&source).is_none());
    assert_eq!(
        db.lock()
            .unwrap()
            .query_row("SELECT count(*) FROM assets", [], |r| r.get::<_, i64>(0))
            .unwrap(),
        1
    );
    let _ = fs::remove_dir_all(root);
}
