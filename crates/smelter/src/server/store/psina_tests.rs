use super::Store;
use anyhow::Result;
use sqlx::{Connection, SqliteConnection};

// Only the access metadata is synthetic here. The underlying server database
// and its migration path are the ones used by serve.
const ADAPTER: &str = "
    CREATE TABLE psina_state(id INTEGER PRIMARY KEY, installation TEXT, mode TEXT, pilot TEXT);
    INSERT INTO psina_state VALUES(1,NULL,'standalone','[]');
    CREATE TABLE psina_jobs(request_id TEXT, fingerprint TEXT, actor TEXT, pipeline_id TEXT);
    CREATE TABLE psina_links(installation TEXT, local_id TEXT, subject TEXT, project TEXT);";

async fn version(db: &mut SqliteConnection) -> Result<i64> {
    Ok(sqlx::query_scalar("PRAGMA user_version")
        .fetch_one(db)
        .await?)
}

#[tokio::test]
async fn psina_fence_preserves_accelerator_floor_and_standalone() -> Result<()> {
    for floor in [9, 10] {
        let dir = tempfile::tempdir()?;
        let root = dir.path();
        let store = Store::open_psina(root).await?;
        let mut tx = store.pool.begin().await?;
        if floor == 10 {
            sqlx::query("PRAGMA user_version=10")
                .execute(&mut *tx)
                .await?;
        }
        sqlx::raw_sql(ADAPTER).execute(&mut *tx).await?;
        smelter_db::init_psina(&mut tx).await?;
        tx.commit().await?;
        assert!(smelter_db::check_directory(root, false).await?);
        for mode in ["pilot", "managed", "standalone"] {
            let managed = mode != "standalone";
            let mut tx = store.pool.begin().await?;
            sqlx::query("UPDATE psina_state SET installation='test',mode=?,pilot=?")
                .bind(mode)
                .bind(if mode == "pilot" { r#"["user"]"# } else { "[]" })
                .execute(&mut *tx)
                .await?;
            smelter_db::switch_mode(&mut tx, managed).await?;
            assert_eq!(
                version(&mut tx).await?,
                if managed { 1000 + floor } else { floor }
            );
            tx.commit().await?;
            assert_eq!(
                smelter_db::check_directory(root, false).await.is_err(),
                managed
            );
            assert!(smelter_db::check_directory(root, true).await?);
            let file = root.join("smelter.db");
            let wal = root.join("smelter.db-wal");
            assert!(smelter_db::switchable_schema(&file, &wal).await.is_err());
            if managed {
                assert!(Store::open(root).await.is_err());
            }
        }
        store.pool.close().await;
        let standalone = Store::open(root).await?;
        standalone.pool.close().await;
    }
    Ok(())
}

#[tokio::test]
async fn psina_legacy_unknown_and_partial_state_fail_closed() -> Result<()> {
    let dir = tempfile::tempdir()?;
    let root = dir.path();
    let store = Store::open(root).await?;
    store.pool.close().await;
    let mut db = SqliteConnection::connect_with(
        &sqlx::sqlite::SqliteConnectOptions::new().filename(root.join("smelter.db")),
    )
    .await?;
    for mutation in [
        ADAPTER,
        "UPDATE psina_state SET mode='managed', installation='test'; PRAGMA user_version=10",
        "CREATE TABLE psina_meta(id INTEGER PRIMARY KEY, format INTEGER); INSERT INTO psina_meta VALUES(1,1)",
        "PRAGMA user_version=1010; UPDATE psina_meta SET format=2",
        "UPDATE psina_meta SET format=1; UPDATE psina_state SET mode='standalone'",
        "PRAGMA user_version=9; ALTER TABLE psina_links RENAME COLUMN subject TO unknown",
        "ALTER TABLE psina_links RENAME COLUMN unknown TO subject; DROP TABLE psina_state",
        "DROP TABLE psina_jobs; DROP TABLE psina_meta; DROP TABLE psina_links; PRAGMA user_version=1009",
    ] {
        sqlx::raw_sql(mutation).execute(&mut db).await?;
        let old = version(&mut db).await?;
        assert!(
            smelter_db::check_directory(root, false).await.is_err(),
            "{mutation}"
        );
        assert!(Store::open_psina(root).await.is_err(), "{mutation}");
        assert_eq!(old, version(&mut db).await?);
    }
    db.close().await?;
    Ok(())
}
