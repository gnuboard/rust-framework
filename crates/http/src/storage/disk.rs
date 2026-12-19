use std::ops::{Bound, RangeBounds};
use std::{fmt, path::PathBuf, pin::Pin, sync::Arc, time::SystemTime};

use bytes::{Bytes, BytesMut};
use futures_util::future::BoxFuture;
use tokio::io::{AsyncSeekExt, AsyncWriteExt};

use super::{NotFound, WriteOptions, bucket::Bucket as _, error, local::Local};
use crate::Result;
use crate::config::filesystems::Promotion;
use crate::stream::{Stream, StreamExt, TryStreamExt};

/// A stream of a file's contents, in chunks. When the read fails partway, the stream yields an
/// error.
pub type ByteStream = Pin<Box<dyn Stream<Item = Result<Bytes>> + Send + 'static>>;
/// A stream of file or directory paths, relative to the disk's root. The disk reads the paths as
/// the stream is polled.
pub type EntryStream = Pin<Box<dyn Stream<Item = Result<String>> + Send + 'static>>;

/// A file's size, MIME type, and modification time.
#[derive(Debug, Clone)]
#[non_exhaustive]
pub struct Metadata {
    /// The file's size in bytes.
    pub size: u64,
    /// The file's MIME type, or `None` when the disk doesn't know it.
    pub content_type: Option<String>,
    /// When the file was last modified, or `None` when the disk doesn't report it.
    pub last_modified: Option<SystemTime>,
}

/// An open file, which [`Disk::read_stream`] and [`Disk::read_range`] return. Its metadata
/// describes the same file that the stream reads, even when another writer replaces the file
/// while it is being read.
#[non_exhaustive]
pub struct ReadFile {
    /// The file's size, MIME type, and modification time.
    pub metadata: Metadata,
    /// The file's contents, or the part of them that [`Disk::read_range`] selects. A read that
    /// fails partway yields an error.
    pub stream: ByteStream,
}

impl fmt::Debug for ReadFile {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("ReadFile")
            .field("metadata", &self.metadata)
            .finish_non_exhaustive()
    }
}

/// A named place to keep files: a local directory, an S3 or Laravel Cloud bucket, or a read-through
/// pair of disks.
///
/// Get a disk with [`storage::disk`](super::disk) or
/// [`storage::default_disk`](super::default_disk). Clones are cheap and share the same disk. A
/// clone of a [fake](super::fake) disk keeps its temporary directory alive.
///
/// ```no_run
/// # async fn example() -> laravel::Result<()> {
/// use laravel::storage;
///
/// let reports = storage::disk("s3")?;
/// reports.put("reports/monthly.csv", "name,total\nTaylor,42\n").await?;
///
/// let contents = reports.get("reports/monthly.csv").await?;
/// # Ok(()) }
/// ```
///
/// Operations on a local disk panic outside an application context. To use a disk in a task,
/// spawn the task with [`laravel::task::spawn`](crate::task::spawn), not `tokio::spawn`.
#[derive(Clone, Debug)]
pub struct Disk(pub(crate) Arc<Backend>);

pub(crate) enum Backend {
    Store(Store),
    ReadThrough {
        primary: Disk,
        fallback: Disk,
        promotion: Promotion,
    },
}

/// A backend that holds files. Writes and promotions always go to a `Store`.
pub(crate) enum Store {
    Local(Arc<Local>),
    #[cfg(feature = "s3")]
    S3(super::s3::S3),
    LaravelCloud(super::laravel_cloud::LaravelCloud),
}

impl fmt::Debug for Backend {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Store(store) => store.fmt(f),
            Self::ReadThrough {
                primary,
                fallback,
                promotion,
            } => f
                .debug_struct("ReadThrough")
                .field("primary", primary)
                .field("fallback", fallback)
                .field("promotion", promotion)
                .finish(),
        }
    }
}

impl fmt::Debug for Store {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Local(local) => f
                .debug_struct("Local")
                .field("root", &local.root)
                .field("fake", &local.fake.as_ref().map(|fake| &fake.name))
                .finish_non_exhaustive(),
            #[cfg(feature = "s3")]
            Self::S3(s3) => f.debug_struct("S3").field("config", &s3.config).finish_non_exhaustive(),
            Self::LaravelCloud(cloud) => f
                .debug_struct("LaravelCloud")
                .field("config", &cloud.config)
                .finish_non_exhaustive(),
        }
    }
}

impl Disk {
    /// Opens a file for streaming, with no limit on its size. On a read-through disk, a file read
    /// from the fallback is copied to the primary before `read_stream` returns, as the disk's
    /// promotion setting specifies.
    ///
    /// # Errors
    ///
    /// Fails with [`NotFound`](super::NotFound) when the file doesn't exist, with
    /// [`InvalidPath`](super::InvalidPath) for an invalid path, or when the disk can't be read. With
    /// [`Promotion::Required`](crate::config::filesystems::Promotion::Required), also fails when
    /// the copy to the primary fails.
    ///
    /// # Panics
    ///
    /// On a local disk, panics outside an application context.
    #[track_caller]
    pub fn read_stream(&self, path: &str) -> impl Future<Output = Result<ReadFile>> + Send {
        crate::error::returned_here(async move {
            let path = normalize(path, false)?;
            self.read(&path).await
        })
    }

    /// Opens part of a file for streaming: the bytes whose offsets are in `range`. A local disk
    /// seeks to the range, and a bucket sends only the range, so reading the end of a large file
    /// doesn't read what comes before it. The returned
    /// [`metadata`](ReadFile::metadata) still describes the whole file.
    ///
    /// ```no_run
    /// # async fn example() -> laravel::Result<()> {
    /// use laravel::storage;
    ///
    /// let videos = storage::disk("s3")?;
    /// let first_mebibyte = videos.read_range("intro.mp4", ..1024 * 1024).await?;
    /// let rest = videos.read_range("intro.mp4", 1024 * 1024..).await?;
    /// # Ok(()) }
    /// ```
    ///
    /// A range that ends after the file does reads to the end of the file. A range that starts
    /// there, an empty range, and any range of an empty file read nothing, so the stream ends
    /// without yielding bytes.
    ///
    /// A read-through disk reads the range from its primary, or from its fallback when the primary
    /// doesn't have the file, and never copies the file.
    ///
    /// # Errors
    ///
    /// Fails with [`NotFound`](super::NotFound) when the file doesn't exist, with
    /// [`InvalidPath`](super::InvalidPath) for an invalid path, or when the disk can't be read. On
    /// a bucket, also fails when the file is replaced between the request for its size and the
    /// request for the range.
    ///
    /// # Panics
    ///
    /// On a local disk, panics outside an application context.
    #[track_caller]
    pub fn read_range(
        &self,
        path: &str,
        range: impl RangeBounds<u64>,
    ) -> impl Future<Output = Result<ReadFile>> + Send {
        let span = Span::new(&range);

        crate::error::returned_here(async move {
            let path = normalize(path, false)?;
            self.read_span(&path, span).await
        })
    }

    fn read_span<'a>(&'a self, path: &'a str, span: Span) -> BoxFuture<'a, Result<ReadFile>> {
        Box::pin(async move {
            match &*self.0 {
                Backend::Store(store) => store.read_span(path, span).await,
                Backend::ReadThrough { primary, fallback, .. } => match primary.read_span(path, span).await {
                    Err(error) if error.is::<NotFound>() => fallback.read_span(path, span).await,
                    result => result,
                },
            }
        })
    }

    fn read<'a>(&'a self, path: &'a str) -> BoxFuture<'a, Result<ReadFile>> {
        Box::pin(async move {
            match &*self.0 {
                Backend::Store(store) => store.read_range(path, None).await,
                Backend::ReadThrough {
                    primary,
                    fallback,
                    promotion,
                } => {
                    match primary.read(path).await {
                        Err(error) if error.is::<NotFound>() => {}
                        result => return result,
                    }
                    let read = fallback.read(path).await?;
                    if *promotion == Promotion::Disabled {
                        return Ok(read);
                    }

                    primary.promote(path, read, *promotion).await
                }
            }
        })
    }

    /// Copies a file that the fallback returned to this primary disk, and returns the file. The
    /// file is spooled to a temporary file first, so the caller reads it once the copy is done.
    async fn promote(&self, path: &str, mut read: ReadFile, promotion: Promotion) -> Result<ReadFile> {
        let file = crate::task::spawn_blocking(tempfile::tempfile).await??;
        let mut spool = tokio::fs::File::from_std(file);
        while let Some(chunk) = read.stream.next().await {
            spool.write_all(&chunk?).await?;
        }
        spool.flush().await?;
        spool.rewind().await?;

        // Another reader may have promoted the file while this one spooled it...
        match self.read(path).await {
            Err(error) if error.is::<NotFound>() => {}
            result => return result,
        }

        let upload = spool.try_clone().await?;
        let upload = super::local::stream_file(upload);
        if let Err(error) = self.write_boxed(path, upload, &WriteOptions::default()).await {
            if promotion == Promotion::Required {
                return Err(error);
            }
            crate::report(error);
        }

        spool.rewind().await?;
        Ok(ReadFile {
            metadata: read.metadata,
            stream: super::local::stream_file(spool),
        })
    }

    async fn write_boxed(&self, path: &str, stream: ByteStream, options: &WriteOptions) -> Result<()> {
        let path = normalize(path, false)?;
        self.write_store().write(&path, stream, options).await
    }

    /// Writes a stream to `path`, replacing any file there. A local disk replaces the file only after
    /// the whole stream is written. A read-through disk writes to its primary.
    ///
    /// # Errors
    ///
    /// Fails with [`InvalidPath`](super::InvalidPath) for an invalid path, with the stream's
    /// error, or when the disk can't be written.
    ///
    /// # Panics
    ///
    /// On a local disk, panics outside an application context.
    #[track_caller]
    pub fn write_stream<S, E>(&self, path: &str, stream: S) -> impl Future<Output = Result<()>> + Send
    where
        S: Stream<Item = std::result::Result<Bytes, E>> + Send + 'static,
        E: Into<crate::Error> + 'static,
    {
        self.write_stream_with_options(path, stream, WriteOptions::default())
    }

    /// Writes a stream as [`write_stream`](Self::write_stream) does, and has a bucket store
    /// `options`, such as a `Content-Disposition`, with the file. A local disk ignores them.
    ///
    /// ```no_run
    /// # async fn example() -> laravel::Result<()> {
    /// use laravel::storage::{self, WriteOptions};
    ///
    /// let export = storage::disk("local")?.read_stream("exports/orders.csv").await?;
    /// storage::disk("s3")?
    ///     .write_stream_with_options(
    ///         "exports/orders.csv",
    ///         export.stream,
    ///         WriteOptions::new().content_disposition("attachment"),
    ///     )
    ///     .await?;
    /// # Ok(()) }
    /// ```
    ///
    /// # Errors
    ///
    /// Fails when [`write_stream`](Self::write_stream) fails, or on a bucket when an option isn't
    /// a valid header value.
    ///
    /// # Panics
    ///
    /// On a local disk, panics outside an application context.
    #[track_caller]
    pub fn write_stream_with_options<S, E>(
        &self,
        path: &str,
        stream: S,
        options: WriteOptions,
    ) -> impl Future<Output = Result<()>> + Send
    where
        S: Stream<Item = std::result::Result<Bytes, E>> + Send + 'static,
        E: Into<crate::Error> + 'static,
    {
        crate::error::returned_here(async move {
            self.write_boxed(path, Box::pin(stream.map_err(Into::into)), &options)
                .await
        })
    }

    /// Writes `contents` to `path`, replacing any file there.
    ///
    /// # Errors
    ///
    /// Fails with [`InvalidPath`](super::InvalidPath) for an invalid path, or when the disk can't
    /// be written.
    ///
    /// # Panics
    ///
    /// On a local disk, panics outside an application context.
    #[track_caller]
    pub fn put(&self, path: &str, contents: impl Contents) -> impl Future<Output = Result<()>> + Send {
        self.put_with_options(path, contents, WriteOptions::default())
    }

    /// Writes `contents` as [`put`](Self::put) does, and has a bucket store `options`, such as a
    /// `Content-Type` or `Content-Disposition`, with the file. A local disk ignores them.
    /// [`WriteOptions`] shows an example.
    ///
    /// # Errors
    ///
    /// Fails when [`put`](Self::put) fails, or on a bucket when an option isn't a valid header
    /// value.
    ///
    /// # Panics
    ///
    /// On a local disk, panics outside an application context.
    #[track_caller]
    pub fn put_with_options(
        &self,
        path: &str,
        contents: impl Contents,
        options: WriteOptions,
    ) -> impl Future<Output = Result<()>> + Send {
        let contents = contents.into_bytes();

        crate::error::returned_here(async move {
            let contents: ByteStream = Box::pin(futures_util::stream::once(async { Ok(contents) }));
            self.write_boxed(path, contents, &options).await
        })
    }

    /// Stores an upload in `directory` under a random 40-character name, and returns its path. The
    /// name ends with the [extension](crate::http::UploadedFile::extension) of the upload's
    /// content, when it has one. An empty `directory` stores the file at the disk's root.
    ///
    /// ```no_run
    /// # async fn example(avatar: laravel::http::UploadedFile) -> laravel::Result<()> {
    /// let path = laravel::storage::disk("public")?.put_file("avatars", &avatar).await?;
    /// # Ok(()) }
    /// ```
    ///
    /// # Errors
    ///
    /// Fails with [`InvalidPath`](super::InvalidPath) for an invalid directory, when the upload
    /// can't be read, or when the disk can't be written.
    ///
    /// # Panics
    ///
    /// On a local disk, panics outside an application context.
    #[track_caller]
    pub fn put_file(
        &self,
        directory: &str,
        file: &crate::http::UploadedFile,
    ) -> impl Future<Output = Result<String>> + Send {
        crate::error::returned_here(async move {
            let mut name = crate::str::random(40);
            if let Some(extension) = file.extension() {
                name.push('.');
                name.push_str(extension);
            }
            self.put_file_as(directory, file, &name).await
        })
    }

    /// Stores an upload as `directory/name`, and returns its path.
    ///
    /// # Errors
    ///
    /// Fails with [`InvalidPath`](super::InvalidPath) for an invalid directory or name, when the
    /// upload can't be read, or when the disk can't be written.
    ///
    /// # Panics
    ///
    /// On a local disk, panics outside an application context.
    #[track_caller]
    pub fn put_file_as(
        &self,
        directory: &str,
        file: &crate::http::UploadedFile,
        name: &str,
    ) -> impl Future<Output = Result<String>> + Send {
        crate::error::returned_here(async move {
            let directory = normalize(directory, true)?;
            let name = normalize(name, false)?;
            let path = if directory.is_empty() {
                name
            } else {
                format!("{directory}/{name}")
            };
            let source = tokio::fs::File::open(file.path()).await?;
            self.write_boxed(&path, super::local::stream_file(source), &WriteOptions::default())
                .await?;
            Ok(path)
        })
    }

    /// Reads a file of up to 8 MiB into memory. For larger files, use
    /// [`get_with_limit`](Self::get_with_limit) or [`read_stream`](Self::read_stream).
    ///
    /// # Errors
    ///
    /// Fails with [`NotFound`](super::NotFound) when the file doesn't exist, with
    /// [`TooLarge`](super::TooLarge) when it's over 8 MiB, or when
    /// [`read_stream`](Self::read_stream) fails.
    ///
    /// # Panics
    ///
    /// On a local disk, panics outside an application context.
    #[track_caller]
    pub fn get(&self, path: &str) -> impl Future<Output = Result<Bytes>> + Send {
        crate::error::returned_here(async move { self.get_with_limit(path, 8 * 1024 * 1024).await })
    }

    /// Reads a file of up to `limit` bytes into memory. The limit also applies to the bytes
    /// actually read, so a file that grows during the read can't exceed it.
    ///
    /// # Errors
    ///
    /// Fails with [`NotFound`](super::NotFound) when the file doesn't exist, with
    /// [`TooLarge`](super::TooLarge) when it's over `limit`, or when
    /// [`read_stream`](Self::read_stream) fails.
    ///
    /// # Panics
    ///
    /// On a local disk, panics outside an application context.
    #[track_caller]
    pub fn get_with_limit(&self, path: &str, limit: u64) -> impl Future<Output = Result<Bytes>> + Send {
        crate::error::returned_here(async move {
            let mut read = self.read_stream(path).await?;
            if read.metadata.size > limit {
                return Err(error::too_large(limit));
            }
            let mut bytes = BytesMut::new();
            while let Some(chunk) = read.stream.next().await {
                let chunk = chunk?;
                if (bytes.len() as u64).saturating_add(chunk.len() as u64) > limit {
                    return Err(error::too_large(limit));
                }
                bytes.extend_from_slice(&chunk);
            }
            Ok(bytes.freeze())
        })
    }

    /// Reads a JSON file of up to 8 MiB as a `T`.
    ///
    /// # Errors
    ///
    /// Fails when [`get`](Self::get) fails, or when the file isn't JSON that matches `T`.
    ///
    /// # Panics
    ///
    /// On a local disk, panics outside an application context.
    #[track_caller]
    pub fn json<T: serde::de::DeserializeOwned>(&self, path: &str) -> impl Future<Output = Result<T>> + Send {
        crate::error::returned_here(async move { Ok(serde_json::from_slice(&self.get(path).await?)?) })
    }

    /// Returns a file's size, MIME type, and modification time. A read-through disk reads them
    /// from the primary when the primary has the file, and otherwise from the fallback, without
    /// copying the file.
    ///
    /// # Errors
    ///
    /// Fails with [`NotFound`](super::NotFound) when the file doesn't exist, with
    /// [`InvalidPath`](super::InvalidPath) for an invalid path, or when the disk can't be read.
    ///
    /// # Panics
    ///
    /// On a local disk, panics outside an application context.
    #[track_caller]
    pub fn metadata(&self, path: &str) -> impl Future<Output = Result<Metadata>> + Send {
        crate::error::returned_here(async move {
            let path = normalize(path, false)?;
            self.metadata_inner(&path).await
        })
    }

    fn metadata_inner<'a>(&'a self, path: &'a str) -> BoxFuture<'a, Result<Metadata>> {
        Box::pin(async move {
            match &*self.0 {
                Backend::Store(store) => store.metadata(path).await,
                Backend::ReadThrough { primary, fallback, .. } => match primary.metadata_inner(path).await {
                    Err(error) if error.is::<NotFound>() => fallback.metadata_inner(path).await,
                    result => result,
                },
            }
        })
    }

    /// Whether a file exists. A read-through disk checks its primary, then its fallback.
    ///
    /// # Errors
    ///
    /// Fails with [`InvalidPath`](super::InvalidPath) for an invalid path, or when the disk can't
    /// be read. A disk that can't be read is an error, not a missing file.
    ///
    /// # Panics
    ///
    /// On a local disk, panics outside an application context.
    #[track_caller]
    pub fn exists(&self, path: &str) -> impl Future<Output = Result<bool>> + Send {
        crate::error::returned_here(async move {
            match self.metadata(path).await {
                Ok(_) => Ok(true),
                Err(error) if error.is::<NotFound>() => Ok(false),
                Err(error) => Err(error),
            }
        })
    }

    /// Whether a file is missing. See [`exists`](Self::exists).
    ///
    /// # Errors
    ///
    /// Fails when [`exists`](Self::exists) fails.
    ///
    /// # Panics
    ///
    /// On a local disk, panics outside an application context.
    #[track_caller]
    pub fn missing(&self, path: &str) -> impl Future<Output = Result<bool>> + Send {
        crate::error::returned_here(async move { Ok(!self.exists(path).await?) })
    }

    /// Whether the disk's bucket exists and the disk's credentials may reach it, as S3's
    /// `HeadBucket` request answers. Use it to check a disk's settings, such as before saving
    /// them, without reading or writing a file. The check ignores the disk's prefix. A
    /// read-through disk checks the bucket of its primary, where it writes, and a
    /// [fake](super::fake) disk always has its bucket.
    ///
    /// ```no_run
    /// # async fn example() -> laravel::Result<()> {
    /// use laravel::storage;
    ///
    /// if !storage::disk("s3")?.bucket_exists().await? {
    ///     // Ask an administrator to create the bucket...
    /// }
    /// # Ok(()) }
    /// ```
    ///
    /// # Errors
    ///
    /// Fails for a local disk, which has no bucket, and when the bucket gives another answer than
    /// that it exists or doesn't, such as when the credentials are wrong or may not reach it, or
    /// when the bucket can't be reached at all.
    #[track_caller]
    pub fn bucket_exists(&self) -> impl Future<Output = Result<bool>> + Send {
        crate::error::returned_here(async move { self.write_store().bucket_exists().await })
    }

    /// The filesystem path of `path` on a local disk, for a tool that needs a real file, such as
    /// an image library or a command-line program. An empty `path` is the disk's root. Returns
    /// `None` for a disk that isn't local, such as an S3 bucket. A read-through disk gives its
    /// primary's path, even for a file that so far exists only on its fallback. The file and its
    /// parent directories don't have to exist yet.
    ///
    /// ```no_run
    /// # fn example() -> laravel::Result<()> {
    /// use laravel::storage;
    ///
    /// if let Some(path) = storage::disk("local")?.path("imports/orders.csv")? {
    ///     // Hand `path` to a program that reads files...
    /// #   let _ = path;
    /// }
    /// # Ok(()) }
    /// ```
    ///
    /// # Errors
    ///
    /// Fails with [`InvalidPath`](super::InvalidPath) for an invalid path.
    #[track_caller]
    pub fn path(&self, path: &str) -> Result<Option<PathBuf>> {
        let path = normalize(path, true)?;

        Ok(match self.write_store() {
            Store::Local(local) => Some(if path.is_empty() {
                local.root.clone()
            } else {
                local.root.join(path)
            }),
            #[cfg(feature = "s3")]
            Store::S3(_) => None,
            Store::LaravelCloud(_) => None,
        })
    }

    /// Returns a file's size in bytes, from [`metadata`](Self::metadata).
    ///
    /// # Errors
    ///
    /// Fails when [`metadata`](Self::metadata) fails.
    ///
    /// # Panics
    ///
    /// On a local disk, panics outside an application context.
    #[track_caller]
    pub fn size(&self, path: &str) -> impl Future<Output = Result<u64>> + Send {
        crate::error::returned_here(async move { Ok(self.metadata(path).await?.size) })
    }

    /// Returns a file's modification time, or `None` when the disk doesn't report it, from
    /// [`metadata`](Self::metadata).
    ///
    /// # Errors
    ///
    /// Fails when [`metadata`](Self::metadata) fails.
    ///
    /// # Panics
    ///
    /// On a local disk, panics outside an application context.
    #[track_caller]
    pub fn last_modified(&self, path: &str) -> impl Future<Output = Result<Option<SystemTime>>> + Send {
        crate::error::returned_here(async move { Ok(self.metadata(path).await?.last_modified) })
    }

    /// Returns a file's MIME type, or `None` when the disk doesn't know it, from
    /// [`metadata`](Self::metadata).
    ///
    /// # Errors
    ///
    /// Fails when [`metadata`](Self::metadata) fails.
    ///
    /// # Panics
    ///
    /// On a local disk, panics outside an application context.
    #[track_caller]
    pub fn mime_type(&self, path: &str) -> impl Future<Output = Result<Option<String>>> + Send {
        crate::error::returned_here(async move { Ok(self.metadata(path).await?.content_type) })
    }

    /// Deletes a file. Deleting a missing file succeeds. A read-through disk deletes the file from
    /// its fallback, then from its primary.
    ///
    /// # Errors
    ///
    /// Fails with [`InvalidPath`](super::InvalidPath) for an invalid path, or when the disk can't
    /// be written.
    ///
    /// # Panics
    ///
    /// On a local disk, panics outside an application context.
    #[track_caller]
    pub fn delete(&self, path: &str) -> impl Future<Output = Result<()>> + Send {
        crate::error::returned_here(async move {
            let path = normalize(path, false)?;
            self.delete_inner(&path).await
        })
    }

    fn delete_inner<'a>(&'a self, path: &'a str) -> BoxFuture<'a, Result<()>> {
        Box::pin(async move {
            match &*self.0 {
                Backend::Store(store) => store.delete(path).await,
                Backend::ReadThrough { primary, fallback, .. } => {
                    if fallback.exists(path).await? {
                        fallback.delete_inner(path).await?;
                    }
                    primary.delete_inner(path).await
                }
            }
        })
    }

    /// Copies a file to `destination` on this disk, replacing any file there.
    ///
    /// # Errors
    ///
    /// Fails with [`NotFound`](super::NotFound) when the file doesn't exist, with
    /// [`InvalidPath`](super::InvalidPath) for an invalid path or a copy onto itself, or when the
    /// disk can't be read or written.
    ///
    /// # Panics
    ///
    /// On a local disk, panics outside an application context.
    #[track_caller]
    pub fn copy(&self, path: &str, destination: &str) -> impl Future<Output = Result<()>> + Send {
        crate::error::returned_here(async move {
            if let Backend::ReadThrough { primary, fallback, .. } = &*self.0 {
                if primary.exists(path).await? {
                    Box::pin(primary.copy(path, destination)).await
                } else {
                    fallback.copy_to_disk_as(primary, path, destination).await
                }
            } else {
                self.copy_to_disk_as(self, path, destination).await
            }
        })
    }

    /// Moves a file to `destination` on this disk, replacing any file there. A local disk renames
    /// the file. Other disks copy the file and then delete the original.
    ///
    /// # Errors
    ///
    /// Fails when [`copy`](Self::copy) fails, or when the original can't be deleted. A failed
    /// deletion leaves both files in place.
    ///
    /// # Panics
    ///
    /// On a local disk, panics outside an application context.
    #[track_caller]
    pub fn move_to(&self, path: &str, destination: &str) -> impl Future<Output = Result<()>> + Send {
        crate::error::returned_here(async move {
            if let Backend::ReadThrough { primary, fallback, .. } = &*self.0 {
                let path = normalize(path, false)?;
                let destination = normalize(destination, false)?;
                if self
                    .deletes_destination(&path, primary.write_store(), &destination)
                    .await?
                {
                    return Err(error::invalid_path(&destination, "can't move a file onto itself"));
                }
                if primary.exists(&path).await? {
                    Box::pin(primary.move_to(&path, &destination)).await?;
                } else {
                    fallback.copy_to_disk_as(primary, &path, &destination).await?;
                }
                if fallback.exists(&path).await? {
                    fallback.delete(&path).await?;
                }
                Ok(())
            } else {
                self.move_to_disk_as(self, path, destination).await
            }
        })
    }

    /// Copies a file to the same path on another disk, such as another S3 bucket. Use
    /// [`copy_to_disk_as`](Self::copy_to_disk_as) to store the file at a different path.
    ///
    /// ```no_run
    /// # async fn example() -> laravel::Result<()> {
    /// use laravel::storage;
    ///
    /// let local = storage::disk("local")?;
    /// local.copy_to_disk(&storage::disk("s3")?, "reports/monthly.csv").await?;
    /// # Ok(()) }
    /// ```
    ///
    /// # Errors
    ///
    /// Fails when [`copy_to_disk_as`](Self::copy_to_disk_as) fails.
    ///
    /// # Panics
    ///
    /// On a local disk, panics outside an application context.
    #[track_caller]
    pub fn copy_to_disk(&self, destination: &Disk, path: &str) -> impl Future<Output = Result<()>> + Send {
        crate::error::returned_here(async move { self.copy_to_disk_as(destination, path, path).await })
    }

    /// Copies a file to `destination_path` on another disk. Between S3 disks, S3 copies the object
    /// itself when it can. Other transfers stream the bytes from one disk to the other.
    ///
    /// # Errors
    ///
    /// Fails with [`InvalidPath`](super::InvalidPath) for an invalid path, or for a transfer onto
    /// the file itself, which includes S3 disks with the same bucket name and key, even on other
    /// endpoints. Also fails when the file can't be read or written.
    ///
    /// # Panics
    ///
    /// On a local disk, panics outside an application context.
    #[track_caller]
    pub fn copy_to_disk_as(
        &self,
        destination: &Disk,
        path: &str,
        destination_path: &str,
    ) -> impl Future<Output = Result<()>> + Send {
        crate::error::returned_here(async move { self.transfer(destination, path, destination_path, false).await })
    }

    /// Moves a file to the same path on another disk, then deletes the original. Use
    /// [`move_to_disk_as`](Self::move_to_disk_as) to store the file at a different path. Another
    /// process may see the file on both disks before the original is deleted.
    ///
    /// # Errors
    ///
    /// Fails when [`move_to_disk_as`](Self::move_to_disk_as) fails.
    ///
    /// # Panics
    ///
    /// On a local disk, panics outside an application context.
    #[track_caller]
    pub fn move_to_disk(&self, destination: &Disk, path: &str) -> impl Future<Output = Result<()>> + Send {
        crate::error::returned_here(async move { self.move_to_disk_as(destination, path, path).await })
    }

    /// Moves a file to `destination_path` on another disk, then deletes the original. A move
    /// within one local root renames the file. Between S3 disks, S3 copies the object itself when
    /// it can. Other transfers stream the bytes. Another process may see the file on both disks
    /// before the original is deleted.
    ///
    /// # Errors
    ///
    /// Fails when [`copy_to_disk_as`](Self::copy_to_disk_as) fails, or when the original can't be
    /// deleted.
    ///
    /// # Panics
    ///
    /// On a local disk, panics outside an application context.
    #[track_caller]
    pub fn move_to_disk_as(
        &self,
        destination: &Disk,
        path: &str,
        destination_path: &str,
    ) -> impl Future<Output = Result<()>> + Send {
        crate::error::returned_here(async move { self.transfer(destination, path, destination_path, true).await })
    }

    async fn transfer(&self, destination: &Disk, path: &str, destination_path: &str, delete: bool) -> Result<()> {
        let path = normalize(path, false)?;
        let destination_path = normalize(destination_path, false)?;
        let source_store = self.read_store(&path).await?;
        let destination_store = destination.write_store();
        if source_store
            .same_object(&path, destination_store, &destination_path)
            .await?
            || (delete
                && self
                    .deletes_destination(&path, destination_store, &destination_path)
                    .await?)
        {
            return Err(error::invalid_path(
                &destination_path,
                "can't transfer a file onto itself",
            ));
        }
        if let Backend::Store(source) = &*self.0
            && destination_store.copy_from(source, &path, &destination_path).await?
        {
            if delete {
                self.delete(&path).await?;
            }
            return Ok(());
        }
        if delete
            && let (Backend::Store(Store::Local(source)), Store::Local(target)) = (&*self.0, destination_store)
            && source.same_root(target).await?
            && source.rename(&path, &destination_path).await?
        {
            return Ok(());
        }
        let read = self.read_stream(&path).await?;
        destination
            .write_boxed(&destination_path, read.stream, &WriteOptions::default())
            .await?;
        if delete {
            self.delete(&path).await?;
        }
        Ok(())
    }

    /// Lists the files directly in the directory at `path`, relative to the disk's root. An empty
    /// `path` lists the root. A read-through disk lists its primary. For an invalid path, the
    /// stream yields an error.
    #[track_caller]
    pub fn files(&self, path: &str) -> EntryStream {
        self.list(path, false, false)
    }

    /// Lists the files in the directory at `path` and its subdirectories, relative to the disk's
    /// root. An empty `path` lists the root. A read-through disk lists its primary. For an invalid
    /// path, the stream yields an error.
    #[track_caller]
    pub fn all_files(&self, path: &str) -> EntryStream {
        self.list(path, true, false)
    }

    /// Lists the directories directly in the directory at `path`, relative to the disk's root. An
    /// empty `path` lists the root. A read-through disk lists its primary. For an invalid path,
    /// the stream yields an error.
    #[track_caller]
    pub fn directories(&self, path: &str) -> EntryStream {
        self.list(path, false, true)
    }

    /// Lists the directories in the directory at `path` and its subdirectories, relative to the
    /// disk's root. An empty `path` lists the root. A read-through disk lists its primary. For an
    /// invalid path, the stream yields an error.
    #[track_caller]
    pub fn all_directories(&self, path: &str) -> EntryStream {
        self.list(path, true, true)
    }

    #[track_caller]
    fn list(&self, path: &str, recursive: bool, directories: bool) -> EntryStream {
        let path = match normalize(path, true) {
            Ok(path) => path,
            Err(e) => return Box::pin(futures_util::stream::once(async { Err(e) })),
        };
        self.write_store().list(path, recursive, directories)
    }

    /// Creates a directory and any missing parent directories. Succeeds when the directory
    /// already exists. A read-through disk creates the directory on its primary. S3 has no
    /// directories, only shared path prefixes, so an S3 disk writes an empty object named after
    /// the directory with a trailing `/`.
    ///
    /// # Errors
    ///
    /// Fails with [`InvalidPath`](super::InvalidPath) for an invalid path, or when the disk can't
    /// be written.
    ///
    /// # Panics
    ///
    /// On a local disk, panics outside an application context.
    #[track_caller]
    pub fn make_directory(&self, path: &str) -> impl Future<Output = Result<()>> + Send {
        crate::error::returned_here(async move {
            let path = normalize(path, false)?;
            self.write_store().make_directory(&path).await
        })
    }

    /// Whether a directory exists. A read-through disk checks its primary, then its fallback.
    ///
    /// # Errors
    ///
    /// Fails with [`InvalidPath`](super::InvalidPath) for an invalid path, or when the disk can't
    /// be read.
    ///
    /// # Panics
    ///
    /// On a local disk, panics outside an application context.
    #[track_caller]
    pub fn directory_exists(&self, path: &str) -> impl Future<Output = Result<bool>> + Send {
        crate::error::returned_here(async move {
            let path = normalize(path, false)?;
            match &*self.0 {
                Backend::Store(store) => store.directory_exists(&path).await,
                Backend::ReadThrough { primary, fallback, .. } => Ok(Box::pin(primary.directory_exists(&path)).await?
                    || Box::pin(fallback.directory_exists(&path)).await?),
            }
        })
    }

    /// Deletes a directory and everything in it. A read-through disk deletes the directory from
    /// its fallback, then from its primary.
    ///
    /// # Errors
    ///
    /// Fails with [`InvalidPath`](super::InvalidPath) for an invalid path, including the disk's
    /// root, or when the disk can't be written.
    ///
    /// # Panics
    ///
    /// On a local disk, panics outside an application context.
    #[track_caller]
    pub fn delete_directory(&self, path: &str) -> impl Future<Output = Result<()>> + Send {
        crate::error::returned_here(async move {
            let path = normalize(path, false)?;
            match &*self.0 {
                Backend::Store(store) => store.delete_directory(&path).await,
                Backend::ReadThrough { primary, fallback, .. } => {
                    if fallback.directory_exists(&path).await? {
                        Box::pin(fallback.delete_directory(&path)).await?;
                    }
                    Box::pin(primary.delete_directory(&path)).await
                }
            }
        })
    }

    pub(crate) fn write_store(&self) -> &Store {
        match &*self.0 {
            Backend::Store(store) => store,
            Backend::ReadThrough { primary, .. } => primary.write_store(),
        }
    }

    /// The store that holds a file now: a read-through disk's primary when the primary has the
    /// file, or else its fallback.
    pub(crate) fn read_store<'a>(&'a self, path: &'a str) -> BoxFuture<'a, Result<&'a Store>> {
        Box::pin(async move {
            match &*self.0 {
                Backend::Store(store) => Ok(store),
                Backend::ReadThrough { primary, fallback, .. } => {
                    if primary.exists(path).await? {
                        primary.read_store(path).await
                    } else {
                        fallback.read_store(path).await
                    }
                }
            }
        })
    }

    fn deletes_destination<'a>(
        &'a self,
        path: &'a str,
        other: &'a Store,
        destination: &'a str,
    ) -> BoxFuture<'a, Result<bool>> {
        Box::pin(async move {
            match &*self.0 {
                Backend::ReadThrough { primary, fallback, .. } => {
                    Ok(primary.deletes_destination(path, other, destination).await?
                        || fallback.deletes_destination(path, other, destination).await?)
                }
                Backend::Store(store) => {
                    if store.same_location(path, other, destination).await? {
                        return Ok(true);
                    }
                    if !self.exists(path).await? {
                        return Ok(false);
                    }
                    store.same_object(path, other, destination).await
                }
            }
        })
    }
}

/// Calls the same method on whichever driver the store holds.
macro_rules! on_driver {
    ($store:expr, $driver:ident => $call:expr) => {
        match $store {
            Store::Local($driver) => $call,
            #[cfg(feature = "s3")]
            Store::S3($driver) => $call,
            Store::LaravelCloud($driver) => $call,
        }
    };
}

impl Store {
    pub(crate) async fn read_range(&self, path: &str, range: Option<&str>) -> Result<ReadFile> {
        on_driver!(self, driver => driver.read_range(path, range).await)
            .map_err(|error| self.failed("read", path, error))
    }

    async fn read_span(&self, path: &str, span: Span) -> Result<ReadFile> {
        if span.is_empty() {
            return Ok(ReadFile {
                metadata: self.metadata(path).await?,
                stream: Box::pin(futures_util::stream::empty()),
            });
        }

        let mut file = self.read_range(path, span.header().as_deref()).await?;
        let (start, length) = span.within(file.metadata.size);
        file.stream = if length == 0 {
            Box::pin(futures_util::stream::empty())
        } else {
            // The driver starts the stream at the range, but a local disk reads on to the file's end...
            debug_assert!(start == span.start, "a range that selects bytes starts within the file");
            super::web::slice(file.stream, 0, length)
        };

        Ok(file)
    }

    async fn write(&self, path: &str, stream: ByteStream, options: &WriteOptions) -> Result<()> {
        on_driver!(self, driver => driver.write(path, stream, options).await)
            .map_err(|error| self.failed("write", path, error))
    }

    async fn metadata(&self, path: &str) -> Result<Metadata> {
        on_driver!(self, driver => driver.metadata(path).await).map_err(|error| self.failed("read", path, error))
    }

    async fn delete(&self, path: &str) -> Result<()> {
        on_driver!(self, driver => driver.delete(path).await).map_err(|error| self.failed("delete", path, error))
    }

    async fn make_directory(&self, path: &str) -> Result<()> {
        on_driver!(self, driver => driver.make_directory(path).await)
            .map_err(|error| self.failed("create", path, error))
    }

    async fn directory_exists(&self, path: &str) -> Result<bool> {
        on_driver!(self, driver => driver.directory_exists(path).await)
    }

    /// A local disk has no bucket, but a fake one stands in for a disk that may have one.
    async fn bucket_exists(&self) -> Result<bool> {
        match self {
            Self::Local(local) if local.fake.is_some() => Ok(true),
            Self::Local(_) => Err(error::unsupported("a local disk has no bucket to check")),
            #[cfg(feature = "s3")]
            Self::S3(s3) => s3
                .bucket_exists()
                .await
                .map_err(|error| self.failed("reach", "", error)),
            Self::LaravelCloud(cloud) => cloud
                .bucket_exists()
                .await
                .map_err(|error| self.failed("reach", "", error)),
        }
    }

    async fn delete_directory(&self, path: &str) -> Result<()> {
        on_driver!(self, driver => driver.delete_directory(path).await)
            .map_err(|error| self.failed("delete", path, error))
    }

    fn list(&self, path: String, recursive: bool, directories: bool) -> EntryStream {
        on_driver!(self, driver => driver.clone().list(path, recursive, directories))
    }

    /// Adds the operation and the file's location to `error`, unless it's a
    /// [`NotFound`](super::NotFound), which already names its path.
    fn failed(&self, operation: &str, path: &str, error: crate::Error) -> crate::Error {
        if error.is::<NotFound>() {
            return error;
        }
        let location = match self {
            Self::Local(local) => local.root.join(path).display().to_string(),
            #[cfg(feature = "s3")]
            Self::S3(s3) => format!("s3://{}/{}", s3.config.bucket, s3.key(path)),
            Self::LaravelCloud(cloud) => format!("laravel-cloud://{}/{path}", cloud.config.bucket),
        };

        error.context(format!("can't {operation} `{location}`"))
    }

    /// Copies an object between buckets on the bucket's side. Returns `false` when the stores
    /// can't, so the caller streams the bytes instead.
    async fn copy_from(&self, source: &Store, path: &str, destination: &str) -> Result<bool> {
        match (source, self) {
            #[cfg(feature = "s3")]
            (Self::S3(source), Self::S3(target)) => target.copy_from(source, path, destination).await,
            (Self::LaravelCloud(source), Self::LaravelCloud(target)) => {
                target.copy_from(source, path, destination).await
            }
            _ => Ok(false),
        }
    }

    pub(crate) fn local_mount(&self) -> Option<&str> {
        match self {
            Self::Local(local) => local.mount.as_deref(),
            _ => None,
        }
    }

    pub(crate) fn fake_without_mount(&self) -> Option<&str> {
        match self {
            Self::Local(local) if local.mount.is_none() => local.fake.as_ref().map(|fake| fake.name.as_str()),
            _ => None,
        }
    }

    pub(crate) fn public_url(&self) -> Result<Option<String>> {
        match self {
            Self::Local(local) => Ok(local
                .url
                .clone()
                .or_else(|| local.mount.clone().filter(|_| local.public))),
            #[cfg(feature = "s3")]
            Self::S3(s3) => s3.public_url().map(Some),
            Self::LaravelCloud(cloud) => Ok(cloud.public_url()),
        }
    }

    async fn same_location(&self, path: &str, other: &Store, destination: &str) -> Result<bool> {
        match (self, other) {
            #[cfg(feature = "s3")]
            // Different endpoints and signing regions may still address the same bucket...
            (Self::S3(a), Self::S3(b)) => Ok(a.config.bucket == b.config.bucket && a.key(path) == b.key(destination)),
            _ if path != destination => Ok(false),
            (Self::Local(a), Self::Local(b)) => a.same_root(b).await,
            (Self::LaravelCloud(a), Self::LaravelCloud(b)) => {
                Ok(a.config.bucket == b.config.bucket && a.config.endpoint == b.config.endpoint)
            }
            _ => Ok(false),
        }
    }

    async fn same_object(&self, path: &str, other: &Store, destination: &str) -> Result<bool> {
        if self.same_location(path, other, destination).await? {
            return Ok(true);
        }
        match (self, other) {
            (Self::Local(a), Self::Local(b)) => a.same_file(path, b, destination).await,
            _ => Ok(false),
        }
    }
}

/// The byte offsets that a [`Disk::read_range`] selects: from `start` up to `end`, or to the end
/// of the file.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct Span {
    start: u64,
    end: Option<u64>,
}

impl Span {
    fn new(range: &impl RangeBounds<u64>) -> Self {
        // No file reaches the last offset, so an end past it is the end of the file...
        let start = match range.start_bound() {
            Bound::Included(start) => *start,
            Bound::Excluded(start) => start.saturating_add(1),
            Bound::Unbounded => 0,
        };
        let end = match range.end_bound() {
            Bound::Included(end) => end.checked_add(1),
            Bound::Excluded(end) => Some(*end),
            Bound::Unbounded => None,
        };

        Self { start, end }
    }

    fn is_empty(self) -> bool {
        self.end.is_some_and(|end| end <= self.start)
    }

    /// The `Range` header that selects the span, or `None` when it's the whole file.
    fn header(self) -> Option<String> {
        match self {
            Self { start: 0, end: None } => None,
            Self { start, end: None } => Some(format!("bytes={start}-")),
            Self { start, end: Some(end) } => Some(format!("bytes={start}-{}", end.saturating_sub(1))),
        }
    }

    /// The first offset and the number of the span's bytes in a file of `size` bytes.
    fn within(self, size: u64) -> (u64, u64) {
        let start = self.start.min(size);
        let end = self.end.unwrap_or(size).min(size);

        (start, end.saturating_sub(start))
    }
}

/// The name prefix of a local write's temporary file, which paths can't use.
pub(super) const TEMPORARY_PREFIX: &str = ".laravel-storage-";

#[track_caller]
pub(crate) fn normalize(path: &str, allow_empty: bool) -> Result<String> {
    if path.starts_with('/') || path.contains('\\') || path.chars().any(char::is_control) {
        return Err(error::invalid_path(
            path,
            "storage paths must be relative and contain no control characters or backslashes",
        ));
    }
    let mut parts = Vec::new();
    for part in path.split('/') {
        if part.starts_with(TEMPORARY_PREFIX) {
            return Err(error::invalid_path(
                path,
                format!("the `{TEMPORARY_PREFIX}` prefix is reserved for unpublished writes"),
            ));
        }
        match part {
            "" | "." => {}
            ".." => return Err(error::invalid_path(path, "parent traversal is forbidden")),
            _ => parts.push(part),
        }
    }
    if parts.is_empty() && !allow_empty {
        return Err(error::invalid_path(path, "an object path is required"));
    }
    Ok(parts.join("/"))
}

/// What [`Disk::put`] writes. Owned bytes or text are taken without copying, and a borrowed
/// `&str`, `&String`, `&[u8]`, or `&Vec<u8>` is copied.
pub trait Contents {
    /// Converts the contents into the bytes to write.
    fn into_bytes(self) -> Bytes;
}

macro_rules! owned_contents {
    ($($type:ty),*) => {$(
        impl Contents for $type {
            fn into_bytes(self) -> Bytes {
                Bytes::from(self)
            }
        }
    )*};
}

owned_contents!(Bytes, Vec<u8>, String, Box<[u8]>);

macro_rules! borrowed_contents {
    ($($type:ty),*) => {$(
        impl Contents for &$type {
            fn into_bytes(self) -> Bytes {
                Bytes::copy_from_slice(AsRef::<[u8]>::as_ref(self))
            }
        }
    )*};
}

borrowed_contents!(str, String, [u8], Vec<u8>);

impl Contents for &Bytes {
    fn into_bytes(self) -> Bytes {
        self.clone()
    }
}

impl<const N: usize> Contents for &[u8; N] {
    fn into_bytes(self) -> Bytes {
        Bytes::copy_from_slice(self)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn spans_select_the_bytes_their_range_does() {
        let excluded = (Bound::Excluded(3), Bound::Included(5));
        for (span, header, within) in [
            (Span::new(&(..)), None, (0, 10)),
            (Span::new(&(0..)), None, (0, 10)),
            (Span::new(&(4..)), Some("bytes=4-"), (4, 6)),
            (Span::new(&(4..8)), Some("bytes=4-7"), (4, 4)),
            (Span::new(&(4..=8)), Some("bytes=4-8"), (4, 5)),
            (Span::new(&(..4)), Some("bytes=0-3"), (0, 4)),
            (Span::new(&excluded), Some("bytes=4-5"), (4, 2)),
            (Span::new(&(4..100)), Some("bytes=4-99"), (4, 6)),
            (Span::new(&(10..20)), Some("bytes=10-19"), (10, 0)),
            (Span::new(&(2..=u64::MAX)), Some("bytes=2-"), (2, 8)),
        ] {
            assert!(!span.is_empty(), "{span:?}");
            assert_eq!(span.header().as_deref(), header, "{span:?}");
            assert_eq!(span.within(10), within, "{span:?}");
        }
        assert_eq!(Span::new(&(..)).within(0), (0, 0));
    }

    #[test]
    fn empty_and_reversed_spans_select_nothing() {
        for (start, end) in [(4, 4), (0, 0), (7, 3)] {
            let span = Span::new(&(start..end));
            assert!(span.is_empty(), "{span:?}");
        }
    }
}
