use laravel::config::database::{ConnectionConfig, Database};
use laravel::db::DatabaseManager;
use serde_json::{Map, Value, json};

#[cfg(feature = "database-sqlite")]
#[tokio::test]
async fn rows_read_into_json_objects_keyed_by_column() -> laravel::Result<()> {
    let mut config = ConnectionConfig::new("sqlite::memory:");
    config.max_connections = 1;
    let db = DatabaseManager::new(&Database::default(), "/tmp").connect(config)?;
    db.query("CREATE TABLE people (id INTEGER PRIMARY KEY, name TEXT NOT NULL, note TEXT NULL, score REAL NOT NULL)")
        .statement()
        .await?;
    db.query("INSERT INTO people (id, name, note, score) VALUES (1, 'Taylor', NULL, 1.5), (2, 'Abigail', 'hi', 2.0)")
        .statement()
        .await?;

    let rows: Vec<Map<String, Value>> = db.table("people").get().await?;
    let rows: Vec<Value> = rows.into_iter().map(Value::Object).collect();
    assert_eq!(
        rows,
        [
            json!({ "id": 1, "name": "Taylor", "note": null, "score": 1.5 }),
            json!({ "id": 2, "name": "Abigail", "note": "hi", "score": 2.0 }),
        ]
    );

    let row: Vec<Map<String, Value>> = db.query("SELECT name, id FROM people WHERE id = 2").select_as().await?;
    assert_eq!(
        row[0].keys().collect::<Vec<_>>(),
        ["name", "id"],
        "the keys keep the columns' order"
    );
    Ok(())
}
