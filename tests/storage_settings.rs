//! Local disk settings, disk paths, and replacing disks while the application runs.

use laravel::Application;
use laravel::config::Env;
use laravel::config::filesystems::{Filesystems, LaravelCloudDisk, LocalDisk, Permissions, ReadThroughDisk};
use laravel::storage::StorageManager;
use laravel::testing::MakesHttpRequests;

fn application() -> Application {
    Application::configure().replace_env(Env::default()).create()
}

fn fixture() -> (tempfile::TempDir, StorageManager) {
    let root = tempfile::tempdir().unwrap();
    let mut config = Filesystems::default();
    config.add_disk("primary", LocalDisk::new("primary"));
    config.add_disk("fallback", LocalDisk::new("fallback"));
    config.add_disk("through", ReadThroughDisk::new("primary", "fallback"));
    config.add_disk("cdn", LocalDisk::new("cdn").url("https://cdn.example.com/files/"));
    config.add_disk("blank", LocalDisk::new("blank").url("  "));
    let manager = StorageManager::new(&config, root.path());
    (root, manager)
}

#[laravel::test(app = crate::storage_settings::application)]
async fn a_local_disk_with_a_url_returns_urls_under_it(_app: Application) {
    let (_root, manager) = fixture();

    assert_eq!(
        manager.disk("cdn").unwrap().url("avatars/a b.png").await.unwrap(),
        "https://cdn.example.com/files/avatars/a%20b.png"
    );
    let blank = manager.disk("blank").unwrap().url("avatar.png").await.unwrap_err();
    assert_eq!(
        blank.to_string(),
        "unsupported storage operation: this disk has no public URL"
    );
    let invalid = manager.build(LocalDisk::new("x").url("cdn.example.com")).unwrap_err();
    assert!(invalid.to_string().contains("isn't valid"), "{invalid}");
}

#[laravel::test(app = crate::storage_settings::application)]
async fn disks_return_where_their_files_are_on_the_server(_app: Application) {
    let (root, manager) = fixture();

    let primary = manager.disk("primary").unwrap();
    assert_eq!(primary.path("").unwrap(), root.path().join("primary"));
    assert_eq!(
        primary.path("reports/./2026.csv").unwrap(),
        root.path().join("primary/reports/2026.csv")
    );
    assert_eq!(
        manager.disk("through").unwrap().path("a.txt").unwrap(),
        root.path().join("primary/a.txt")
    );
    assert!(primary.path("../outside").is_err());

    let cloud = manager
        .build(LaravelCloudDisk::new(
            "bucket",
            "https://account.r2.cloudflarestorage.com",
            "key",
            "secret",
        ))
        .unwrap();
    let error = cloud.path("a.txt").unwrap_err();
    assert_eq!(
        error.to_string(),
        "unsupported storage operation: only local disks keep their files on the server"
    );
}

#[laravel::test(app = crate::storage_settings::application)]
async fn blank_urls_of_buckets_count_as_none(_app: Application) {
    let (_root, manager) = fixture();
    let cloud = manager
        .build(
            LaravelCloudDisk::new("bucket", "https://account.r2.cloudflarestorage.com", "key", "secret")
                .public_url(" "),
        )
        .unwrap();
    assert_eq!(
        cloud.url("a.txt").await.unwrap_err().to_string(),
        "unsupported storage operation: this disk has no public URL"
    );

    #[cfg(feature = "s3")]
    {
        use laravel::config::filesystems::S3Disk;

        let mut config = S3Disk::new("bucket", "eu-west-1");
        config.endpoint = Some(String::new());
        config.public_url = Some("   ".into());
        let disk = manager.build(config).unwrap();
        assert_eq!(
            disk.url("a.txt").await.unwrap(),
            "https://bucket.s3.eu-west-1.amazonaws.com/a.txt"
        );
    }
}

#[cfg(unix)]
#[laravel::test(app = crate::storage_settings::application)]
async fn local_disks_create_files_and_directories_with_their_permissions(_app: Application) {
    use std::os::unix::fs::PermissionsExt;

    let root = tempfile::tempdir().unwrap();
    let permissions = Permissions {
        private_file: 0o640,
        private_directory: 0o750,
        ..Permissions::default()
    };
    let mut config = Filesystems::default();
    config.add_disk("shared", LocalDisk::new("shared").permissions(permissions));
    config.add_disk(
        "published",
        LocalDisk::new("published").public().permissions(Permissions::default()),
    );
    let manager = StorageManager::new(&config, root.path());

    let shared = manager.disk("shared").unwrap();
    shared.put("reports/2026/march.csv", "a,b").await.unwrap();
    shared.make_directory("archive/old").await.unwrap();
    manager
        .disk("published")
        .unwrap()
        .put("images/logo.png", "png")
        .await
        .unwrap();

    let mode = |path: &str| std::fs::metadata(root.path().join(path)).unwrap().permissions().mode() & 0o777;
    assert_eq!(mode("shared/reports/2026/march.csv"), 0o640);
    assert_eq!(mode("shared/reports/2026"), 0o750);
    assert_eq!(mode("shared/reports"), 0o750);
    assert_eq!(mode("shared/archive/old"), 0o750);
    assert_eq!(mode("published/images/logo.png"), 0o644);
    assert_eq!(mode("published/images"), 0o755);
}

#[laravel::test(app = crate::storage_settings::application)]
async fn replaced_disks_are_used_from_the_next_lookup(_app: Application) {
    let (root, manager) = fixture();
    let before = manager.disk("primary").unwrap();
    let through = manager.disk("through").unwrap();

    manager.set_disk("primary", LocalDisk::new("moved")).unwrap();

    before.put("old.txt", "old").await.unwrap();
    manager.disk("primary").unwrap().put("new.txt", "new").await.unwrap();
    assert!(root.path().join("primary/old.txt").exists());
    assert!(root.path().join("moved/new.txt").exists());
    assert_eq!(through.path("a").unwrap(), root.path().join("primary/a"));
    assert_eq!(
        manager.disk("through").unwrap().path("a").unwrap(),
        root.path().join("moved/a")
    );

    manager.set_disk("archive", LocalDisk::new("archive")).unwrap();
    manager.set_default_disk("archive").unwrap();
    assert_eq!(
        manager.default_disk().unwrap().path("").unwrap(),
        root.path().join("archive")
    );
    assert_eq!(
        manager.set_default_disk("missing").unwrap_err().to_string(),
        "disk `missing` isn't defined"
    );
}

#[laravel::test(app = crate::storage_settings::application)]
async fn a_replacement_that_fails_keeps_the_disk(_app: Application) {
    let (root, manager) = fixture();

    let mount = manager
        .set_disk("public", LocalDisk::new("elsewhere").mount("/elsewhere").public())
        .unwrap_err();
    assert_eq!(
        mount.to_string(),
        "the disk configuration is invalid: the mount settings of disk `public` can't change while the application runs"
    );
    let private = manager
        .set_disk("public", LocalDisk::new("elsewhere").mount("/storage"))
        .unwrap_err();
    assert!(private.to_string().contains("mount settings"), "{private}");
    assert!(manager.set_disk("primary", LocalDisk::new("")).is_err());
    assert!(
        manager
            .set_disk("primary", ReadThroughDisk::new("unknown", "fallback"))
            .is_err()
    );

    assert_eq!(
        manager.disk("primary").unwrap().path("").unwrap(),
        root.path().join("primary")
    );
    manager
        .set_disk("public", LocalDisk::new("elsewhere").mount("/storage").public())
        .unwrap();
    assert_eq!(
        manager.disk("public").unwrap().path("").unwrap(),
        root.path().join("elsewhere")
    );
}

#[laravel::test(app = crate::storage_settings::application)]
async fn a_disk_can_be_faked_after_the_application_resolved_it(_app: Application) {
    let (root, manager) = fixture();
    let real = manager.disk("primary").unwrap();
    assert!(manager.fake("primary").is_err());

    let fake = manager.fake_from_now("primary").unwrap();
    manager.disk("primary").unwrap().put("file.txt", "fake").await.unwrap();
    fake.assert_contents("file.txt", "fake").await;
    assert!(!real.exists("file.txt").await.unwrap());
    assert!(!root.path().join("primary/file.txt").exists());
}

fn mounted(root: &std::path::Path) -> Application {
    let root = root.to_owned();
    Application::configure()
        .replace_env(Env::default())
        .with_config(move |config, _| {
            config.app.base_path = root;
            config.app.key = Some(laravel::crypt::Encrypter::generate_key(
                laravel::crypt::Cipher::Aes256Cbc,
            ));
            config.filesystems.add_disk(
                "public",
                LocalDisk::new("public-files")
                    .mount("/media")
                    .public()
                    .without_uploads(),
            );
        })
        .create()
}

#[tokio::test]
async fn a_mount_without_uploads_serves_downloads_only() {
    let root = tempfile::tempdir().unwrap();
    let app = mounted(root.path());

    let error = app
        .scope(async || {
            let disk = laravel::storage::disk("public").unwrap();
            disk.put("hello.txt", "hello").await.unwrap();
            disk.temporary_upload_url("new.txt", std::time::Duration::from_secs(60))
                .await
                .unwrap_err()
        })
        .await;
    assert_eq!(
        error.to_string(),
        "unsupported storage operation: this disk's mount doesn't accept uploads"
    );

    app.get("/media/hello.txt").await.assert_ok().assert_see("hello");
    app.put("/media/new.txt")
        .json(serde_json::json!("uploaded"))
        .await
        .assert_status(405)
        .assert_header("allow", "GET, HEAD");
    assert!(!root.path().join("public-files/new.txt").exists());
}
