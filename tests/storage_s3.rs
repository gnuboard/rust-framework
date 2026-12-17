//! Run against a disposable S3-compatible server with `LARAVEL_TEST_S3_ENDPOINT` set.

use std::sync::{Arc, Mutex};
use std::time::Duration;

use aws_sdk_s3::{
    Client,
    config::{BehaviorVersion, Credentials, Region},
};
use aws_smithy_http_client::tls::{Provider, rustls_provider::CryptoMode};
use bytes::Bytes;
use futures_util::{StreamExt, TryStreamExt, stream};
use laravel::config::filesystems::{Filesystems, LaravelCloudDisk, S3Credentials, S3Disk};
use laravel::storage::{Disk, StorageManager, WriteOptions};
use laravel::time::ToSpan;

#[tokio::test]
#[ignore = "requires a disposable S3 server with storage-test / storage-test-secret credentials"]
async fn s3_and_laravel_cloud_buckets_stream_transfer_paginate_and_sign_without_acls() {
    let _ = rustls::crypto::aws_lc_rs::default_provider().install_default();
    let endpoint =
        std::env::var("LARAVEL_TEST_S3_ENDPOINT").expect("set LARAVEL_TEST_S3_ENDPOINT to a disposable server");
    let client = Client::from_conf(
        aws_sdk_s3::Config::builder()
            .behavior_version(BehaviorVersion::latest())
            .http_client(
                aws_smithy_http_client::Builder::new()
                    .tls_provider(Provider::Rustls(CryptoMode::AwsLc))
                    .build_https(),
            )
            .region(Region::new("us-east-1"))
            .credentials_provider(Credentials::new(
                "storage-test",
                "storage-test-secret",
                None,
                None,
                "test",
            ))
            .endpoint_url(&endpoint)
            .force_path_style(true)
            .build(),
    );
    // The Laravel Cloud driver signs its own requests, so the server checks its signatures too...
    for laravel_cloud in [false, true] {
        let prefix = format!("laravel-{}", ulid::Ulid::generate().to_string().to_lowercase());
        let buckets = [format!("{prefix}-a"), format!("{prefix}-b")];
        for bucket in &buckets {
            client.create_bucket().bucket(bucket).send().await.unwrap();
        }
        let mut config = Filesystems::default();
        for (name, bucket) in ["a", "b"].into_iter().zip(&buckets) {
            if laravel_cloud {
                let mut disk = LaravelCloudDisk::new(bucket, &endpoint, "storage-test", "storage-test-secret");
                disk.region = "us-east-1".into();
                config.add_disk(name, disk);
            } else {
                let mut disk = S3Disk::new(bucket, "us-east-1").prefix(format!("/team one/{name}/"));
                disk.endpoint = Some(endpoint.clone());
                disk.path_style = true;
                disk.credentials = Some(S3Credentials {
                    access_key: "storage-test".into(),
                    secret_key: "storage-test-secret".into(),
                    session_token: None,
                });
                config.add_disk(name, disk);
            }
        }
        let root = tempfile::tempdir().unwrap();
        let manager = StorageManager::new(&config, root.path());
        let source = manager.disk("a").unwrap();
        let destination = manager.disk("b").unwrap();
        assert!(!source.exists("missing").await.unwrap());
        assert!(
            source
                .get("missing")
                .await
                .unwrap_err()
                .is::<laravel::storage::NotFound>()
        );
        source.put("hello.txt", "hello").await.unwrap();
        if !laravel_cloud {
            let config = S3Disk::new(&buckets[0], "us-east-1")
                .endpoint(&endpoint)
                .path_style()
                .credentials("storage-test", "storage-test-secret");
            let bucket = manager.build(config.clone()).unwrap();
            let sibling = manager.build(config.prefix("team one/ab")).unwrap();
            assert_eq!(bucket.get("team one/a/hello.txt").await.unwrap(), "hello");
            assert!(
                source
                    .move_to_disk_as(&bucket, "hello.txt", "team one/a/hello.txt")
                    .await
                    .unwrap_err()
                    .is::<laravel::storage::InvalidPath>()
            );
            source.move_to_disk(&sibling, "hello.txt").await.unwrap();
            assert!(!source.exists("hello.txt").await.unwrap());
            assert_eq!(bucket.get("team one/ab/hello.txt").await.unwrap(), "hello");
            sibling.move_to_disk(&source, "hello.txt").await.unwrap();

            bucket.put("team one/ab/other", "outside").await.unwrap();
            source.make_directory("docs").await.unwrap();
            source.put("docs/report.txt", "report").await.unwrap();
            assert_eq!(source.directories("").try_collect::<Vec<_>>().await.unwrap(), ["docs"]);
            assert_eq!(
                source.files("docs").try_collect::<Vec<_>>().await.unwrap(),
                ["docs/report.txt"]
            );
            source.delete_directory("docs").await.unwrap();
            assert!(!source.directory_exists("docs").await.unwrap());
            assert_eq!(
                source.all_files("").try_collect::<Vec<_>>().await.unwrap(),
                ["hello.txt"]
            );
            bucket.delete("team one/ab/other").await.unwrap();
        }
        assert_eq!(
            source.mime_type("hello.txt").await.unwrap().as_deref(),
            Some("text/plain")
        );

        let chunks = [
            Bytes::from(vec![b'a'; 8 * 1024 * 1024]),
            Bytes::from_static(b"distinct tail"),
        ];
        source
            .write_stream(
                "nested/a + résumé.bin",
                stream::iter(chunks.clone().into_iter().map(Ok::<_, std::io::Error>)),
            )
            .await
            .unwrap();
        assert_eq!(
            source.size("nested/a + résumé.bin").await.unwrap(),
            8 * 1024 * 1024 + 13
        );
        source
            .copy_to_disk_as(&destination, "nested/a + résumé.bin", "copied.bin")
            .await
            .unwrap();
        assert!(source.exists("nested/a + résumé.bin").await.unwrap());
        let copied = destination.get_with_limit("copied.bin", 9 * 1024 * 1024).await.unwrap();
        assert_eq!(&copied[..8 * 1024 * 1024], chunks[0].as_ref());
        assert_eq!(&copied[8 * 1024 * 1024..], b"distinct tail");
        let disk = destination.clone();
        let app = laravel::Application::configure()
            .replace_env(laravel::config::Env::default())
            .with_routing(move |routing, _| {
                routing.api(move |route| {
                    route.get("/file", move || {
                        let disk = disk.clone();
                        async move { disk.response("copied.bin") }
                    });
                });
            })
            .create();
        use laravel::testing::MakesHttpRequests;
        let response = app.get("/api/file").header("range", "bytes=8388608-").await;
        response
            .assert_status(206)
            .assert_header("content-range", "bytes 8388608-8388620/8388621");
        assert_eq!(response.text(), "distinct tail");
        source
            .move_to_disk_as(&destination, "nested/a + résumé.bin", "moved.bin")
            .await
            .unwrap();
        assert!(!source.exists("nested/a + résumé.bin").await.unwrap());
        assert_eq!(
            destination.get_with_limit("moved.bin", 9 * 1024 * 1024).await.unwrap(),
            copied
        );

        let upload = source
            .temporary_upload_url_with_type("direct.txt", Duration::from_secs(60), "text/plain")
            .await
            .unwrap();
        let rejected = reqwest::Client::new()
            .put(&upload.url)
            .header("content-type", "text/html")
            .body("wrong type")
            .send()
            .await
            .unwrap();
        assert_eq!(rejected.status(), 403);
        reqwest::Client::new()
            .put(upload.url)
            .headers(upload.headers)
            .body("direct upload")
            .send()
            .await
            .unwrap()
            .error_for_status()
            .unwrap();
        let download = source
            .download("direct.txt")
            .unwrap()
            .name("Q1 & Q2.csv")
            .content_type("text/csv")
            .temporary_url(Duration::from_secs(60))
            .await
            .unwrap();
        assert_eq!(source.get("direct.txt").await.unwrap(), "direct upload");
        let response = reqwest::get(download).await.unwrap().error_for_status().unwrap();
        assert_eq!(response.headers()["content-type"], "text/csv");
        assert_eq!(
            response.headers()["content-disposition"],
            "attachment; filename=\"Q1 & Q2.csv\""
        );
        assert_eq!(response.text().await.unwrap(), "direct upload");

        stream::iter(0..1003)
            .map(|index| {
                let source = source.clone();
                async move {
                    source.put(&format!("pages/{index:04}"), "x").await.unwrap();
                }
            })
            .buffer_unordered(16)
            .collect::<Vec<_>>()
            .await;
        let mut paths: Vec<String> = source.all_files("pages").try_collect().await.unwrap();
        paths.sort();
        assert_eq!(paths.len(), 1003);
        assert_eq!(paths.first().unwrap(), "pages/0000");
        assert_eq!(paths.last().unwrap(), "pages/1002");

        let failed = stream::iter([
            Ok(Bytes::from(vec![b'z'; 8 * 1024 * 1024])),
            Err(std::io::Error::other("source failed")),
        ]);
        assert!(source.write_stream("interrupted", failed).await.is_err());
        assert!(!source.exists("interrupted").await.unwrap());
        tokio::time::timeout(Duration::from_secs(10), async {
            loop {
                if client
                    .list_multipart_uploads()
                    .bucket(&buckets[0])
                    .send()
                    .await
                    .unwrap()
                    .uploads()
                    .is_empty()
                {
                    break;
                }
                tokio::time::sleep(Duration::from_millis(50)).await;
            }
        })
        .await
        .expect("failed multipart upload should be aborted");

        for disk in [&source, &destination] {
            let files: Vec<String> = disk.all_files("").try_collect().await.unwrap();
            for path in files {
                disk.delete(&path).await.unwrap();
            }
        }
        for bucket in &buckets {
            client.delete_bucket().bucket(bucket).send().await.unwrap();
        }
    }
}

#[tokio::test]
async fn aws_urls_follow_the_bucket_addressing_style() {
    let mut config = Filesystems::default();
    config.add_disk("virtual", S3Disk::new("reports", "eu-west-1"));
    let mut path_style = S3Disk::new("my.reports", "eu-west-1");
    path_style.path_style = true;
    config.add_disk("path", path_style);
    let root = tempfile::tempdir().unwrap();
    let manager = StorageManager::new(&config, root.path());

    assert_eq!(
        manager.disk("virtual").unwrap().url("a b.pdf").await.unwrap(),
        "https://reports.s3.eu-west-1.amazonaws.com/a%20b.pdf"
    );
    assert_eq!(
        manager.disk("path").unwrap().url("a b.pdf").await.unwrap(),
        "https://s3.eu-west-1.amazonaws.com/my.reports/a%20b.pdf"
    );
}

#[tokio::test]
async fn aws_prefix_applies_to_public_and_signed_urls() {
    use laravel::config::Env;
    let _ = rustls::crypto::aws_lc_rs::default_provider().install_default();
    let env = Env::from_iter([("AWS_BUCKET", "reports"), ("AWS_PREFIX", "/team one//./2026/")]);
    let config = S3Disk::from_env(&env).credentials("test", "test-secret").path_style();
    let root = tempfile::tempdir().unwrap();
    let manager = StorageManager::new(&Filesystems::default(), root.path());
    assert!(manager.build(config.clone().prefix("a/../b")).is_err());
    let disk = manager.build(config.clone()).unwrap();
    assert_eq!(
        disk.url("a b.pdf").await.unwrap(),
        "https://s3.us-east-1.amazonaws.com/reports/team%20one/2026/a%20b.pdf"
    );
    let cdn = manager
        .build(config.public_url("https://cdn.example.com/docs/"))
        .unwrap();
    assert_eq!(
        cdn.url("a b.pdf").await.unwrap(),
        "https://cdn.example.com/docs/team%20one/2026/a%20b.pdf"
    );
    let expires = Duration::from_secs(60);
    let upload = cdn.temporary_upload_url("a b.pdf", expires).await.unwrap();
    assert!(!upload.headers.contains_key("x-amz-acl"));
    for url in [upload.url, cdn.temporary_url("a b.pdf", expires).await.unwrap()] {
        assert!(url.contains("/reports/team%20one/2026/a%20b.pdf?"), "{url}");
    }
}

#[tokio::test]
async fn backend_errors_name_the_operation_and_the_object() {
    let _ = rustls::crypto::aws_lc_rs::default_provider().install_default();
    let mut disk = S3Disk::new("reports", "us-east-1");
    disk.endpoint = Some("http://127.0.0.1:9".into());
    disk.path_style = true;
    disk.credentials = Some(S3Credentials {
        access_key: "storage-test".into(),
        secret_key: "storage-test-secret".into(),
        session_token: None,
    });
    let mut config = Filesystems::default();
    config.add_disk("unreachable", disk);
    config.add_disk(
        "unreachable-cloud",
        LaravelCloudDisk::new("reports", "http://127.0.0.1:9", "storage-test", "storage-test-secret"),
    );
    let root = tempfile::tempdir().unwrap();
    let manager = StorageManager::new(&config, root.path());

    for (name, scheme) in [("unreachable", "s3"), ("unreachable-cloud", "laravel-cloud")] {
        let disk = manager.disk(name).unwrap();
        let errors = [
            ("write", disk.put("q3/summary.txt", "x").await.unwrap_err()),
            ("read", disk.get("q3/summary.txt").await.unwrap_err()),
        ];

        for (operation, error) in errors {
            let message = format!("{error:#}");
            assert!(
                message.starts_with(&format!("can't {operation} `{scheme}://reports/q3/summary.txt`: ")),
                "{message}"
            );
        }
    }
}

#[tokio::test]
async fn requests_to_a_server_that_never_answers_time_out() {
    let _ = rustls::crypto::aws_lc_rs::default_provider().install_default();
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let endpoint = format!("http://{}", listener.local_addr().unwrap());
    tokio::spawn(async move {
        let mut sockets = Vec::new();
        while let Ok((socket, _)) = listener.accept().await {
            sockets.push(socket);
        }
    });
    let mut config = Filesystems::default();
    config.add_disk(
        "silent",
        S3Disk::new("reports", "us-east-1")
            .endpoint(endpoint)
            .path_style()
            .credentials("storage-test", "storage-test-secret")
            .timeout(200.milliseconds()),
    );
    let root = tempfile::tempdir().unwrap();
    let disk = StorageManager::new(&config, root.path()).disk("silent").unwrap();

    let written = tokio::time::timeout(Duration::from_secs(10), disk.put("q3/summary.txt", "x")).await;

    assert!(written.expect("the write didn't time out").is_err());
}

/// A request that a [`FakeBucket`] received: its method, path, and query, and its headers.
type Received = (String, axum::http::HeaderMap);

/// A server in the test that answers as a bucket holding one object, `digits.txt`, and one empty
/// object, `empty.txt`, would. It accepts every write.
struct FakeBucket {
    endpoint: String,
    received: Arc<Mutex<Vec<Received>>>,
}

impl FakeBucket {
    async fn start() -> Self {
        let _ = rustls::crypto::aws_lc_rs::default_provider().install_default();
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let endpoint = format!("http://{}", listener.local_addr().unwrap());
        let received = Arc::<Mutex<Vec<Received>>>::default();
        let log = Arc::clone(&received);
        let router = axum::Router::new()
            .fallback(move |request: axum::extract::Request| {
                let log = Arc::clone(&log);
                async move {
                    let (parts, body) = request.into_parts();
                    axum::body::to_bytes(body, usize::MAX).await.unwrap();
                    let line = format!("{} {}", parts.method, parts.uri);
                    let response = Self::answer(&parts);
                    log.lock().unwrap().push((line, parts.headers));
                    response
                }
            })
            .layer(axum::extract::DefaultBodyLimit::disable());
        tokio::spawn(async move { axum::serve(listener, router).await.unwrap() });

        Self { endpoint, received }
    }

    fn answer(request: &axum::http::request::Parts) -> axum::http::Response<axum::body::Body> {
        use axum::body::Body;
        use axum::http::{Method, Response};

        let query = request.uri.query().unwrap_or_default();
        let response = Response::builder().header("etag", "\"v1\"");
        let answered = match request.method {
            Method::POST if query.contains("uploads") => response.body(Body::from(
                "<InitiateMultipartUploadResult><UploadId>upload-1</UploadId></InitiateMultipartUploadResult>",
            )),
            Method::POST => response.body(Body::from(
                "<CompleteMultipartUploadResult><ETag>\"v1\"</ETag></CompleteMultipartUploadResult>",
            )),
            Method::GET | Method::HEAD => {
                let object = match request.uri.path() {
                    "/bucket/digits.txt" => "0123456789",
                    "/bucket/empty.txt" => "",
                    _ => {
                        let missing = "<Error><Code>NoSuchKey</Code><Message>missing</Message></Error>";
                        let body = if request.method == Method::HEAD { "" } else { missing };
                        return Response::builder().status(404).body(Body::from(body)).unwrap();
                    }
                };
                let response = response.header("content-type", "text/plain");
                if request.method == Method::HEAD {
                    response.header("content-length", object.len()).body(Body::empty())
                } else if let Some(range) = request.headers.get("range") {
                    let range = range.to_str().unwrap().strip_prefix("bytes=").unwrap();
                    let (start, end) = range.split_once('-').unwrap();
                    let (start, end): (usize, usize) = (start.parse().unwrap(), end.parse().unwrap());
                    response
                        .status(206)
                        .header("content-range", format!("bytes {start}-{end}/{}", object.len()))
                        .body(Body::from(&object[start..=end]))
                } else {
                    response.body(Body::from(object))
                }
            }
            _ => response.body(Body::empty()),
        };

        answered.unwrap()
    }

    /// The bucket as an S3 disk and as a Laravel Cloud disk.
    fn disks(&self) -> [Disk; 2] {
        let manager = StorageManager::new(&Filesystems::default(), std::path::Path::new("/"));
        let s3 = S3Disk::new("bucket", "us-east-1")
            .endpoint(&self.endpoint)
            .path_style()
            .credentials("storage-test", "storage-test-secret");
        let cloud = LaravelCloudDisk::new("bucket", &self.endpoint, "storage-test", "storage-test-secret");

        [manager.build(s3).unwrap(), manager.build(cloud).unwrap()]
    }

    fn take(&self) -> Vec<Received> {
        std::mem::take(&mut *self.received.lock().unwrap())
    }
}

#[tokio::test]
async fn buckets_store_the_write_options_of_single_and_multipart_uploads() {
    let bucket = FakeBucket::start().await;
    let options = WriteOptions::new()
        .content_type("application/pdf")
        .content_disposition("attachment;  filename=\"Q1.pdf\"")
        .cache_control("public, max-age=60");
    let large = [Bytes::from(vec![b'a'; 8 * 1024 * 1024]), Bytes::from_static(b"tail")];

    for disk in bucket.disks() {
        disk.put_with_options("guide.html", "%PDF-1.4", options.clone())
            .await
            .unwrap();
        disk.write_stream_with_options(
            "large.html",
            stream::iter(large.clone().map(Ok::<_, std::io::Error>)),
            options.clone(),
        )
        .await
        .unwrap();

        let received = bucket.take();
        let (put, put_headers) = &received[0];
        let (start, start_headers) = &received[1];
        assert!(put.starts_with("PUT /bucket/guide.html"), "{put}");
        assert!(start.starts_with("POST /bucket/large.html?uploads"), "{start}");
        for headers in [put_headers, start_headers] {
            assert_eq!(headers["content-type"], "application/pdf");
            assert_eq!(headers["content-disposition"], "attachment;  filename=\"Q1.pdf\"");
            assert_eq!(headers["cache-control"], "public, max-age=60");
        }
        // Two parts and the completion follow, and the object's headers belong to none of them...
        assert_eq!(received.len(), 5, "{received:?}");
        assert!(
            received[2..]
                .iter()
                .all(|(_, headers)| !headers.contains_key("content-disposition"))
        );
    }
}

#[tokio::test]
async fn buckets_keep_the_extensions_type_without_options_and_refuse_broken_ones() {
    let bucket = FakeBucket::start().await;

    for disk in bucket.disks() {
        disk.put("photo.png", "png").await.unwrap();
        disk.put_with_options(
            "photo.png",
            "png",
            WriteOptions::new().content_disposition("attachment"),
        )
        .await
        .unwrap();
        let received = bucket.take();
        assert_eq!(received[0].1["content-type"], "image/png");
        assert!(!received[0].1.contains_key("content-disposition"));
        assert!(!received[0].1.contains_key("cache-control"));
        assert_eq!(received[1].1["content-type"], "image/png");
        assert_eq!(received[1].1["content-disposition"], "attachment");

        let broken = WriteOptions::new().content_disposition("attachment\r\nx-amz-acl: public-read");
        let error = disk.put_with_options("a.txt", "a", broken).await.unwrap_err();
        assert!(format!("{error:#}").contains("content-disposition"), "{error:#}");
        assert!(bucket.take().is_empty(), "nothing is sent");
    }
}

#[tokio::test]
async fn buckets_send_only_the_bytes_of_a_range() {
    let bucket = FakeBucket::start().await;
    let read = async |disk: &Disk, path: &str, range: (std::ops::Bound<u64>, std::ops::Bound<u64>)| {
        let file = disk.read_range(path, range).await?;
        let size = file.metadata.size;
        let chunks: Vec<Bytes> = file.stream.try_collect().await?;
        Ok::<_, laravel::Error>((String::from_utf8(chunks.concat()).unwrap(), size))
    };
    use std::ops::Bound::{Excluded, Included, Unbounded};

    for disk in bucket.disks() {
        for (range, expected, requested) in [
            ((Included(2), Excluded(5)), "234", Some("bytes=2-4")),
            ((Included(7), Excluded(100)), "789", Some("bytes=7-9")),
            ((Included(8), Unbounded), "89", Some("bytes=8-9")),
            ((Included(0), Unbounded), "0123456789", None),
            ((Included(10), Unbounded), "", None),
            ((Included(3), Excluded(3)), "", None),
        ] {
            let (contents, size) = read(&disk, "digits.txt", range).await.unwrap();
            assert_eq!((contents.as_str(), size), (expected, 10), "{range:?}");
            let sent = bucket.take();
            let ranges: Vec<&str> = sent
                .iter()
                .filter_map(|(_, headers)| headers.get("range")?.to_str().ok())
                .collect();
            assert_eq!(ranges, requested.into_iter().collect::<Vec<_>>(), "{range:?}");
        }

        assert_eq!(
            read(&disk, "empty.txt", (Included(0), Excluded(5))).await.unwrap(),
            (String::new(), 0)
        );
        assert_eq!(
            read(&disk, "empty.txt", (Unbounded, Unbounded)).await.unwrap(),
            (String::new(), 0)
        );
        for range in [(Included(0), Excluded(5)), (Unbounded, Unbounded)] {
            let missing = read(&disk, "missing.txt", range).await.unwrap_err();
            assert!(missing.is::<laravel::storage::NotFound>(), "{missing}");
        }
        bucket.take();
    }
}
