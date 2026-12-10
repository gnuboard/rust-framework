use std::path::{Path, PathBuf};
use std::time::Duration;

use laravel::Application;
use laravel::cache;
use laravel::config::Env;
use laravel::config::cache::FileStore;

use crate::cache::store_contract;

const MINUTE: Duration = Duration::from_secs(60);

fn app(root: &Path) -> Application {
    let root = root.to_owned();
    Application::configure()
        .replace_env(Env::default())
        .with_config(move |config, _| {
            config.app.base_path = root;
            config.cache.add_store("file", FileStore::default());
            config
                .cache
                .add_store("apart", FileStore::new("cache/values").lock_path("cache/locks"));
        })
        .create()
}

/// Every file under a directory, at any depth.
fn files(directory: &Path) -> Vec<PathBuf> {
    let Ok(entries) = std::fs::read_dir(directory) else {
        return Vec::new();
    };
    let mut files = Vec::new();
    for entry in entries {
        let path = entry.unwrap().path();
        if path.is_dir() {
            files.extend(self::files(&path));
        } else {
            files.push(path);
        }
    }
    files
}

#[tokio::test]
async fn the_file_store_keeps_the_store_contract() -> laravel::Result<()> {
    let root = tempfile::tempdir()?;
    let app = app(root.path());

    app.scope(async || store_contract(&app, &cache::store("file")?).await)
        .await?;
    app.scope(async || store_contract(&app, &cache::store("apart")?).await)
        .await
}

#[tokio::test]
async fn values_are_files_named_after_the_hash_of_their_key() -> laravel::Result<()> {
    let root = tempfile::tempdir()?;
    let app = app(root.path());
    let data = root.path().join("storage/framework/cache/data");

    app.scope(async || -> laravel::Result<()> {
        app.travel_to("2026-10-12T12:00:00Z".parse::<laravel::time::Timestamp>()?);
        let store = cache::store("file")?;
        store.put("user", "Taylor", MINUTE).await?;

        let [file] = files(&data).try_into().expect("one file");
        let name = file.file_name().unwrap().to_str().unwrap().to_owned();
        assert_eq!(name.len(), 40, "a SHA-1 hash");
        assert_eq!(
            file.strip_prefix(&data).unwrap(),
            Path::new(&name[..2]).join(&name[2..4]).join(&name)
        );
        let expiration = 1_791_806_400 + 60;
        assert_eq!(std::fs::read_to_string(&file)?, format!("{expiration}\"Taylor\""));

        let lock = store.lock("reports", MINUTE);
        assert!(lock.acquire().await?);
        assert_eq!(files(&data.join("locks")).len(), 1);
        store.flush().await?;
        assert_eq!(files(&data).len(), 1, "only the lock is left");
        assert!(lock.is_owned().await?);

        store.put("expired", 1, Duration::from_secs(1)).await?;
        app.travel(Duration::from_secs(1));
        assert_eq!(store.get::<i64>("expired").await?, None);
        assert_eq!(files(&data).len(), 1, "reading an expired value deletes its file");

        Ok(())
    })
    .await
}

#[tokio::test]
async fn applications_that_share_a_directory_share_values_and_locks() -> laravel::Result<()> {
    let root = tempfile::tempdir()?;
    let first = app(root.path());
    let second = app(root.path());

    first
        .scope(async || cache::store("file")?.put("greeting", "Hello", MINUTE).await)
        .await?;
    let lock = first
        .scope(async || Ok::<_, laravel::Error>(cache::store("file")?.lock("import", MINUTE)))
        .await?;
    assert!(first.scope(async || lock.acquire().await).await?);

    second
        .scope(async || -> laravel::Result<()> {
            let store = cache::store("file")?;
            assert_eq!(store.get::<String>("greeting").await?.as_deref(), Some("Hello"));
            assert!(!store.lock("import", MINUTE).acquire().await?);
            assert_eq!(store.increment_or_add("visits", 1, MINUTE).await?, 1);
            Ok(())
        })
        .await?;
    first
        .scope(async || -> laravel::Result<()> {
            assert_eq!(cache::store("file")?.increment("visits", 2).await?, Some(3));
            Ok(())
        })
        .await
}

#[tokio::test]
async fn concurrent_increments_on_one_file_are_not_lost() -> laravel::Result<()> {
    let root = tempfile::tempdir()?;
    let app = app(root.path());

    app.scope(async || -> laravel::Result<()> {
        let store = cache::store("file")?;
        store.put("count", 0, MINUTE).await?;
        let increments = (0..50).map(|_| {
            let store = store.clone();
            laravel::task::spawn(async move { store.increment("count", 1).await })
        });
        for increment in futures_util::future::join_all(increments).await {
            increment??;
        }
        assert_eq!(store.get::<i64>("count").await?, Some(50));
        Ok(())
    })
    .await
}
