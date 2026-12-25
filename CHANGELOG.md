# Laravel Rust Changelog

## [Unreleased](https://github.com/laravel/rust-framework/compare/v0.4.0...0.x)

### Unique job dispatch results

Awaiting `queue::dispatch`, `queue::bulk`, or `queue::chain` now returns `Option<JobId>`, `Vec<Option<JobId>>`, and `Option<ChainDispatched>`, yielding `None` when a unique job is skipped because another dispatch already holds its lock.

### IPv6 rate limits

Laravel now [limits guest requests](docs/rate-limiting.md) by IPv6 `/64` network and login attempts by login and network. IPv4 limits still apply per address. Use `request.ip_network()` for the same behavior in custom limits.

### Lost database connections

Before reusing a database connection, Laravel now pings it if it has been idle for more than one second instead of one minute. Laravel sends no pings while the pool is idle.

Laravel now retries reads and writes once on a new connection if the database connection drops. Remove calls to `retry_on_lost_connection()`. Laravel skips the retry for cursors and queries inside transactions. If the database committed a write before the connection dropped, the retry can apply it twice.

### Deferred callbacks

`laravel::defer(|| async { .. })` runs a callback after the server has sent the response, or once a console command or queued job ends, as Laravel's `defer()` does. Callbacks run only after a successful response, command, or job unless marked `always`, and a named callback replaces earlier ones with its name or is cancelled with `laravel::defer::forget`. See [the lifecycle guide](docs/lifecycle.md#deferred-callbacks).

### Failover mailers

A failover mailer now skips a mailer that failed for 60 seconds and keeps sending through the mailer that worked until that one fails, as PHP Laravel's does. `MailerConfig::retry_after` changes the period. When every mailer failed within it, the send fails without trying any.

### Added

* [`url::signed_path`](docs/urls.md) signs a path and its query string without the scheme and host, as PHP Laravel's `absolute: false` does, and `Request::has_valid_relative_signature` checks one in a handler.
* `contains_case_sensitive` matches literal text and tells upper and lower case apart [on every database](docs/queries.md).
* Models may implement [`saved` and `deleted` hooks](docs/models.md#after-write-hooks), which run after a create, update, or restore saved the model and after a delete removed its row, at the moments Eloquent fires its `saved` and `deleted` events.
* [`AnyMorph`](docs/model-relationships.md#the-morph-map) lets a `#[morph_to]` relationship hold any model of the morph map that packages fill with `model::register_morph::<N>()` as they boot, as PHP Laravel's `Relation::morphMap` does. A row that names a model the map doesn't hold reads as an unresolved value instead of failing the query, unless `model::enforce_morph_map(true)`.
* `schema().create_database(name)` and `schema().drop_database_if_exists(name)` [create and drop databases](docs/schema.md#creating-and-dropping-databases) from a server connection, as PHP Laravel's `Schema::createDatabase` and `Schema::dropDatabaseIfExists` do, with the schema options' character set and collation on MySQL and MariaDB, the encoding on PostgreSQL, and a file on SQLite.
* A custom validation rule may [reject a field with several messages](docs/validation.md#custom-rules), with `field.reject_all(..)` or `RuleError::invalid_all(..)`, as a PHP Laravel rule that calls `$fail` more than once does. `RuleError` has a new variant, `InvalidAll`, so a `match` on it needs another arm.
* `Route::id` and `Router::route_mut`, or `Router::named_mut` by name, [change a route after other routes are registered](docs/routing.md#changing-routes-later), as code that keeps PHP Laravel's `Route` objects does.
* [`MailerConfig::round_robin`](docs/mail.md#round-robin) spreads email over several mailers in turn, as PHP Laravel's `roundrobin` mailer does.
* The SMTP mailer logs in with [`CRAM-MD5`, `LOGIN`, `PLAIN`, or `XOAUTH2`](docs/mail.md#smtp), in that order among those the server offers, and tries the next after a refusal, as PHP Laravel does. A server that offers no login gets the email without one, with a warning, where the send used to fail.
* A queued email that doesn't set its sender is from the sender the worker has when it sends the email, as in PHP Laravel, so `mail::manager().configure(..)` reaches email already in the queue.
* A process manager can [restart the server without dropping connections](docs/deployment.md#restarting-without-dropping-connections). `serve` and `reverb:start` accept connections on a socket passed with `LISTEN_FDS`, the long-running commands report readiness to `NOTIFY_SOCKET`, and `LARAVEL_STOP_ON_STDIN_CLOSE=1` stops them gracefully once standard input closes, which also works on Windows.
* [`Schema::tables`](docs/schema.md#inspecting-the-schema) returns each table's `size` in bytes on MySQL and MariaDB.
* [`console::command_crate`](docs/console.md#registering-commands) returns the crate that defines a command, whether the command is a function or a struct.
* `Console::notify_ready` lets [a long-running command of your own](docs/deployment.md#restarting-without-dropping-connections) tell its process manager that it's ready. `console::shutdown_signal` waits for Ctrl+C or `SIGTERM` in code without a `Console`.
* `SERVER_IGNORE_INVALID_JSON` treats [a malformed JSON body](docs/requests.md#the-raw-body-and-json) as no input, as PHP Laravel does, instead of responding with `400`.
* [Parameter constraints](docs/routing.md#restricting-parameter-values), such as `where_number("id")` and `where_matches("name", "[a-z]+")`, leave a request whose value doesn't fit to the next route that matches.
* `queue::manager().pause_workers_asking(..)` lets your application [pause its workers](docs/queues.md#pausing-workers-from-your-application), such as during maintenance. `queue:work --force` takes jobs anyway.
* `SERVER_VALIDATE_LISTS_LIKE_PHP_LARAVEL` checks [the items of a list that failed its own rules](docs/validation.md#database-records), and orders their errors, as PHP Laravel does.
* `mail::manager().configure(..)` [changes mailers and the sender](docs/mail.md#changing-mail-settings-while-running) while the application runs, such as after an administrator saves an SMTP server. Failover mailers use the new settings too.
* `mail::build` sends one email with [settings that aren't saved yet](docs/mail.md#trying-settings-before-saving-them), and `mail::to(..).from(..)` sets one email's sender.
* `Smtp::peer_fingerprint_of`, `source_ip`, and `max_per_second` [choose a mail server's certificate, the address to connect from, and how many emails go out each second](docs/mail.md#smtp). `require_tls`, `without_auto_tls`, and `without_peer_verification` choose how the connection is encrypted.
* The SES mailer [goes through the proxy](docs/mail.md#amazon-ses) that `HTTPS_PROXY` names, except for the hosts in `NO_PROXY`.
* `laravel::auth::USER_ID_KEY` names the session key that holds the logged-in user's ID.
* A trusted proxy's `X-Forwarded-Proto` of `on`, `ssl`, or `1` [means HTTPS](docs/middleware.md#trusting-proxies), as in PHP Laravel.
* `Smtp::trust_system_roots` accepts a mail server's certificate from an authority that the operating system trusts.
* `REDIS_PREFIX` adds [a prefix to every Redis key and channel](docs/redis.md#key-prefix), so applications can share a server. Laravel puts it where PHP Laravel's `phpredis` client does.
* `put_with_options` and `write_stream_with_options` store [a `Content-Type`, `Content-Disposition`, and `Cache-Control`](docs/filesystem.md#headers-of-stored-files) with a file on S3 and Laravel Cloud disks.
* `Disk::read_range` streams [part of a file](docs/filesystem.md#reading-part-of-a-file) without reading the bytes before it.
* [`foundation::InternalRequest`](docs/requests.md#requesting-your-own-routes) sends a request to one of the application's own routes in the same process, through the global middleware and the route's own, in a context of its own.
* [`Next::through`](docs/middleware.md#choosing-middleware-by-name) puts middleware chosen for one request in front of the rest of its stack, and `MiddlewareAliases` makes them from names such as `throttle:60`.
* [`config::replace_app_debug`](docs/configuration.md#changing-debug-mode-while-the-application-runs) turns debug mode on or off while the application runs, and `config::current_app_debug` returns the mode in use.
* `CacheHeaders` has `no_transform`, `proxy_revalidate`, `stale_while_revalidate`, `stale_if_error`, and `etag_value`.
* The `cors` configuration has `host_paths`, and `HandleCors::like_php_laravel` also matches whole URLs such as `https://api.example.com/api/*`.
* `SERVER_PRECOGNITION_LIKE_PHP_LARAVEL` sends the session and `XSRF-TOKEN` cookies on precognitive responses and lets them redirect back.
* `Client::proxy` and `PendingRequest::proxy` send requests through HTTP, SOCKS4, and SOCKS5 proxies.
* `db::show_bound_values`, `QueryInfo::values`, and `QueryInfo::to_raw_sql` log queries with their values while debugging.
* An SMTP mailer whose scheme isn't `smtp` or `smtps`, such as a mistyped `MAIL_SCHEME`, fails each send before it connects, instead of sending without encryption.
* `CacheHeaders::revalidating` compares the request with an `ETag` or `Last-Modified` header that the handler set, and leaves empty responses alone, as PHP Laravel does.
* A session cookie that is too large for browsers follows the mode that `config::replace_app_debug` set.
* `SERVER_TIMEOUT_EXCLUDES_BODY` leaves the time a handler waits for the request's body out of [the route's timeout](docs/middleware.md#timeouts), as PHP's `max_execution_time` leaves out the upload. `SERVER_BODY_TIMEOUT` still ends a body that stops arriving.
* `col("login").prefix(3)` [returns the first characters of a text](docs/queries.md#comparing-columns-and-values), counting characters rather than bytes on every database, so queries can select, group, and order by it without raw SQL.
* `Auth::logout_keeping_session` [logs the user out](docs/authentication.md#logging-out-keeping-the-session) but keeps the session's ID, CSRF token, and data, as PHP Laravel's `Auth::logout` does.
* `TrustedProxies::resolve_with` [reads a request as other trusted proxies would](docs/middleware.md#trusting-proxies), without trusting them, `TrustProxies::try_at` is public, and `request.removed_forwarded_header_values()` returns the forwarded headers Laravel removed with their values.
* A route's `constraints()` [returns the patterns of its constrained parameters](docs/routing.md#listing-your-routes), including its groups', and `laravel::routing::routes()` returns the application's route table where there's no `Application` at hand, as PHP Laravel's `Route::getRoutes()` does.
* `db::when(condition, value).when(..).otherwise(value)` builds [a `case` expression](docs/queries.md#comparing-columns-and-values) that compiles to the same `case when .. then .. else .. end` on every database, so queries can select, filter, and order by a value chosen row by row without raw SQL.
* `Disk::bucket_exists` and `storage::bucket_exists` [check a disk's bucket](docs/filesystem.md#checking-the-bucket) with S3's `HeadBucket` request on S3 and Laravel Cloud disks: `true` when the bucket answers, `false` when it doesn't exist, and an error when the credentials may not reach it.
* `Env::dotenv_entries(dir)` returns [the variables that the application's environment file sets](docs/configuration.md#a-file-for-each-environment), read by the same rules as the application reads them, so a program the application starts can receive them, as PHP Laravel's child processes do. `Env::environment_file_path(dir)` returns the file. `Env::dotenv_file_entries(path)` reads one named file by the same rules, such as `.env.testing`, which a testing application reads whatever the environment.
* `schema().databases()` [lists the databases on the server](docs/schema.md#creating-and-dropping-databases), leaving out MySQL's and MariaDB's own databases, as PHP Laravel's `Schema::getSchemas` does there, and PostgreSQL's template databases.
* Every command accepts [`--env=<name>`](docs/console.md#the-environment-option), as PHP Laravel's console does: the application reads `.env.<name>` instead of `.env` when it exists, and runs in that environment. A command can no longer define an `--env` argument of its own.

### Changed

* `.env` files now [follow PHP Laravel's syntax](docs/configuration.md#environment-configuration). Only `${NAME}` refers to a variable, so a password such as `pa$sword` or `abc$` reads as written. The [upgrade guide](docs/upgrade.md#unreleased) lists what else reads differently.
* `Console::is_interactive` returns `true` in a test that [scripts answers](docs/console.md#testing-commands), so you can test what a command asks only when someone is there to answer.
* Route parameters such as `{user}` no longer accept a value with [an encoded slash](docs/routing.md#encoded-slashes). Read the [upgrade guide](docs/upgrade.md#unreleased) if your routes need one.
* `Auth::validate` now works on routes without a session, such as stateless `/api/*` login endpoints and routes authenticated by a `RequestGuard`, whenever the application registers a session guard for the user type.
* When the process's `APP_ENV` names an environment and [a file for it](docs/configuration.md#a-file-for-each-environment), such as `.env.production`, sits next to `.env`, the application reads that file instead of `.env`, as PHP Laravel does.
* An [`AnyMorph`](docs/model-relationships.md#the-morph-map) type column that reads more than 1,024 names outside the morph map no longer fails the query: the process keeps the first 1,024 names, and each later value owns its name. So `MorphType` is no longer `Copy`: clone it where you copied it. `MorphType::name` and `AnyMorph::name` now borrow the name instead of returning a `&'static str`, `MorphType::is` takes `&self`, and `MorphKey::morph` is no longer `const`. See the [upgrade guide](docs/upgrade.md#unreleased).

### Fixed

* `update!` and `UpdateBuilder` now keep an explicit `updated_at` value even when it equals the value the model already holds, instead of replacing it with the current time.
* Scoped futures and panic-catching wrappers now keep large futures off the stack in debug builds, preventing stack overflows on 2 MiB worker and test threads when running scheduled tasks, nested `Context::scope` calls, or synchronous queue jobs.
* `#[derive(Section)]` fields combining `separator` with a string `default` now split the default on the separator instead of failing to compile.

## [v0.4.0](https://github.com/laravel/rust-framework/compare/v0.3.0...v0.4.0) - 2026-12-16

### Unique jobs

Use `#[job(unique)]` to [ignore duplicate dispatches](docs/queues.md#unique-jobs) while a job is waiting or running. Return a `unique_id` to keep one job per record, or use `#[job(unique_for = 1.hours())]` to limit how long the lock lasts. [#1124](https://github.com/laravel/rust-framework/pull/1124)

### Relationship queries

You can now [filter an eager load](docs/model-relationships.md#constraining-eager-loads) and decide whether to keep users who have no matching posts. [#1111](https://github.com/laravel/rust-framework/pull/1111)

| Method | Which users appear? | Which posts load? |
| --- | --- | --- |
| `with_where(User::posts, published)` | All users | Published posts only |
| `with_required(User::posts)` | Users with at least one post | All their posts |
| `with_required_where(User::posts, published)` | Users with at least one published post | Published posts only |

Pass the same condition to `with_count_where` to count matching posts without loading them. If you already have a user or a list of users, `load_where` loads only matching posts.

### Added

* [Transaction observers](docs/database.md#observing-a-transaction) (`db::observe_transaction` and `Transaction::observe`) let you check or await whether a transaction or savepoint committed, rolled back, or ended with an unknown outcome, even if an after-commit callback fails.
* [`context::on_finish` and `context::on_finish_for`](docs/context.md#finish-callbacks) let handlers and packages run async cleanup or flush buffered changes once a request, command, job, scheduled task, background task, or streamed response producer finishes. [#1183](https://github.com/laravel/rust-framework/pull/1183)
* [`chunk_by_id` and `lazy_by_id`](docs/queries.md#chunking-and-streaming) now support UUID, ULID, and string keys. If a page ends with a NULL key, the stream returns an error instead of silently skipping the remaining rows.
* [Conditional validation rules](docs/validation.md#conditional-rules) now match any value in an array, vector, or slice. You may pass enum variants directly, as in `required_if(status, [Status::Shipped, Status::Delivered])`. To keep comparing an entire array, use `required_if(ids, json!([1, 2]))`. [#1201](https://github.com/laravel/rust-framework/pull/1201)
* [`event::has_listeners::<OrderPlaced>()`](docs/events.md#dispatching-events) lets you skip work that only registered listeners need. [#1181](https://github.com/laravel/rust-framework/pull/1181)
* [Batch tests](docs/queues.md#testing-batches) can assert directly on batched jobs, including jobs inside chains within a batch, with `assert_batched_job`, `assert_batched_job_where`, `assert_batched_job_times`, and `batched_jobs`.
* [`View::with_value`](docs/views.md#passing-minijinja-values) passes a `minijinja::Value`, such as an object with methods, to a template without serializing it to JSON. [#1206](https://github.com/laravel/rust-framework/pull/1206)
* [Laravel Precognition](docs/validation.md#precognition) lets Inertia validate fields as users fill out a form. Call `precognitive()` on a route or group to check the rules on `Valid<T>` without running the handler. [#1127](https://github.com/laravel/rust-framework/pull/1127)
* [Optional filters](docs/queries.md#combining-conditions) skip missing values with `eq_if_some` and `contains_if_some`. `db::any_present` joins conditions with `or` and skips the group when none apply.
* [Isolatable commands](docs/console.md#isolatable-commands) let callers pass `--isolated` to skip a command when another instance holds the lock. Use `#[command("reports:generate", isolated)]` to take the lock on every run. [#1123](https://github.com/laravel/rust-framework/pull/1123)
* The [query builder](docs/queries.md#retrieving-rows) now returns a `404` for missing rows when you use `first_or_fail` or `find_or_fail`.
* [`request.bound()`](docs/routing.md#records-in-route-parameters) and [validation rules](docs/validation.md#authorizing-with-a-policy) can infer the route parameter from the model's name in snake case, such as `{blog_post}` for `BlogPost`. You may still name the parameter explicitly.
* [Form inputs](docs/validation.md#adding-rules-from-the-request) can combine `rules = Self::rules` with `anyone`, `authenticated`, or a policy.
* [S3 disks](docs/filesystem.md#s3-compatible-disks) now support `connect_timeout` to limit how long opening a connection takes and `timeout` to limit each request attempt. [#1121](https://github.com/laravel/rust-framework/pull/1121)
* [Mail tests](docs/mail.md#testing) can check recipients with `assert_sent_to` and `assert_queued_to`.
* [Authentication events](docs/authentication.md#events) let you listen for logins, lockouts, logouts, password resets, and email verification. You can also dispatch `Registered` from your sign-up handler. [#411](https://github.com/laravel/rust-framework/pull/411)
* [`auth.attempt(...).throttle(limit)`](docs/authentication.md#throttling-login-attempts) limits login attempts by email address or username and IP address. A successful login clears the count.
* [`attach_missing`](docs/model-relationships.md#attaching-and-syncing-join-rows) adds missing links to a many-to-many relationship and keeps existing links. If you pass join row values, Laravel writes them on both new and existing links. [#706](https://github.com/laravel/rust-framework/pull/706), [#1118](https://github.com/laravel/rust-framework/pull/1118)
* [Request guards](docs/authentication.md#fallback-guards) can try another guard with `or`, fall back to the session with `or_session`, or allow guests with `optional`. Handlers can extract `Option<Authenticated<User>>` to accept guests. [#548](https://github.com/laravel/rust-framework/pull/548), [#656](https://github.com/laravel/rust-framework/pull/656)
* `remember_for` sets how long remembered logins last. `logout_current_device` signs the user out on this device without invalidating remembered logins elsewhere. [#790](https://github.com/laravel/rust-framework/pull/790), [#383](https://github.com/laravel/rust-framework/pull/383)
* `create!`, `update!`, and fill structs accept `T` or `&T` for a `Json<T>` column. [#839](https://github.com/laravel/rust-framework/pull/839)
* Database connections can request a [fresh password](docs/database.md#short-lived-passwords) each time they open, including an Amazon RDS IAM token. `db::in_transaction()` reports whether the default connection has an open transaction. [#1090](https://github.com/laravel/rust-framework/pull/1090), [#994](https://github.com/laravel/rust-framework/pull/994)
* Migrations can use `timestamp_tz`, `timestamps_tz`, and `soft_deletes_tz` for time zone-aware timestamps on PostgreSQL. [#980](https://github.com/laravel/rust-framework/pull/980)
* `Response::error`, `errors::public_message`, and `Response::with_body` let middleware [format JSON errors](docs/errors.md#formatting-json-error-responses) without exposing internal details. Error reporters can opt into backtraces outside debug mode and read `Error::frames()`. [#1102](https://github.com/laravel/rust-framework/pull/1102), [#961](https://github.com/laravel/rust-framework/pull/961)
* `laravel event:list` shows listeners in execution order. `JobProcessed` now carries the error when a job fails, retries, or hits a rate limit. [#582](https://github.com/laravel/rust-framework/pull/582), [#408](https://github.com/laravel/rust-framework/pull/408)
* `assert_see_text`, `assert_dont_see_text`, and `assert_see_text_in_order` check response text while ignoring HTML tags and normalizing whitespace. [#717](https://github.com/laravel/rust-framework/pull/717)
* `Disk::path` returns the filesystem path of a file on a local disk. [#698](https://github.com/laravel/rust-framework/pull/698)
* [S3 disks](docs/filesystem.md#s3-compatible-disks) can share a bucket with separate path prefixes. Set `AWS_PREFIX` or call `S3Disk::prefix` to keep file paths relative to each disk. If you use an `S3Disk` struct literal, add `prefix: String::new()` to keep using the bucket root. [#1125](https://github.com/laravel/rust-framework/pull/1125)
* [Social login](docs/social-login.md#dynamic-client-credentials) can use a different OAuth client and callback URL for each login, such as a client stored in your database. Pass it to `social::provider(..).client(..)` before `redirect()` and `user()`. [#1205](https://github.com/laravel/rust-framework/pull/1205)
* `#[derive(laravel::Enum)]` exposes `VARIANTS` in declaration order. [#439](https://github.com/laravel/rust-framework/pull/439)
* Packages can [register additional service providers](docs/packages.md#registering-additional-providers) without asking applications to register each one. [#976](https://github.com/laravel/rust-framework/pull/976)
* [Reverb middleware](docs/websockets.md#middleware) runs in front of the `reverb:start` server. Register it with `with_reverb(|reverb, _| { reverb.middleware(...); })`. It takes the same `#[middleware]` functions as `with_middleware` and runs before the WebSocket upgrade and the HTTP API. [#1163](https://github.com/laravel/rust-framework/pull/1163)
* [`console.search`](docs/console.md#searching) runs a query each time the user types and returns the value of the result they pick, such as a user's ID. Commands no longer need to load every record into a `choice` menu. Tests answer it with `expects_search`.

### Changed

* [Transactions](docs/database.md#transactions) on writable SQLite connections now use `BEGIN IMMEDIATE` so competing writers wait before reading data they plan to update. [#1208](https://github.com/laravel/rust-framework/pull/1208)
* `one_of`, `not_one_of`, `contains`, and `doesnt_contain` now take an array in `#[validate]` attributes, including for a single value. You can pass [enum variants](docs/validation.md#enum-and-id-fields) directly. See the [upgrade guide](docs/upgrade.md#v0-4-0). [#1201](https://github.com/laravel/rust-framework/pull/1201)
* `laravel::str::Ulid` now displays and stores lowercase values. Check the [upgrade guide](docs/upgrade.md#v0-4-0) before querying existing uppercase keys on case-sensitive databases. The guide also covers models that already use the name `load_where`. [#988](https://github.com/laravel/rust-framework/pull/988), [#1111](https://github.com/laravel/rust-framework/pull/1111)
* `first_or_create` and `update_or_create` now require a lookup condition at compile time. [#1066](https://github.com/laravel/rust-framework/pull/1066)
* `queue:clear` asks for confirmation in production. Pass `--force` in unattended scripts. [#826](https://github.com/laravel/rust-framework/pull/826)
* `Decimal::round` rounds halfway values away from zero. [#386](https://github.com/laravel/rust-framework/pull/386)
* Multipart bodies not read as a Laravel form, such as with Axum's `Multipart`, are now held to `LimitBody` instead of `LimitUploads`.

### Fixed

* On PostgreSQL and SQLite, `cursor_paginate` now uses a row comparison when every ordered column sorts in the same direction, and bounds the first column when sort directions are mixed, so deep pages seek into a composite index instead of scanning every row before the cursor.
* `required_if`, `required_if_accepted`, `required_if_declined`, `prohibited_if_accepted`, and `prohibited_if_declined` now read an unchecked checkbox's `#[serde(default)]` value. For example, `required_if(same_as_shipping, false)` applies when a browser leaves the box out of the form. If Laravel can't decode a parent object, conditional rules ignore its nested fields.
* `load`, `load_missing`, `load_count` and the other aggregate loaders now query each model's own connection when a list holds models from several connections. Before, the whole list read from the first model's connection, so models that shared a key could receive another connection's records. Nested relations in `load_missing` follow the same rule. [#1191](https://github.com/laravel/rust-framework/pull/1191)
* On MySQL and MariaDB, writing a date, time, timestamp, or bytes into a JSON path now stores the same JSON as PostgreSQL and SQLite, such as `"2026-12-14T10:00:00Z"`, instead of a MySQL datetime without its offset or a base64 string. [#1200](https://github.com/laravel/rust-framework/pull/1200)
* Closed several request and WebSocket memory amplification paths: Reverb now discards untrusted `channel_data` on public channels and defers parsing until authorization succeeds; `Precognition-Validate-Only` matches field patterns without compiling a regex; JSON parsing charges non-empty objects and arrays against `LimitBody`'s key budget; multipart uploads enforce per-part header size, part count, and field-name byte limits; validation redirects bound flashed `_old_input` (and oversized `cookie` session payloads skip encryption); `Rule::allowed_keys` and `Rule::required_keys` validate array indexes numerically with a capped unexpected-key list; and validation skips recording per-item presentation maps when there are no decode failures or conflicts.
* When a list exceeds `max_items`, Laravel skips `exists` and `unique` checks for all its items, even when you add the limit with a dotted field name or Precognition selects only the items.
* Validation redirects now use the same transformed input for the form name and old input, so `transform_input` no longer runs twice for the same body when Laravel flashes it.
* Scoped route bindings now reject unrelated models instead of looking up the child without its parent. [#1103](https://github.com/laravel/rust-framework/pull/1103)
* `fresh` and `refresh` read from the write connection so a lagging replica can't return stale data after a write. [#1094](https://github.com/laravel/rust-framework/pull/1094)
* Routes now match by HTTP method, so a static path for one method no longer hides a parameterized route for another. `HEAD` requests can reach the corresponding `GET` route. [#1000](https://github.com/laravel/rust-framework/pull/1000), [#1036](https://github.com/laravel/rust-framework/pull/1036)
* `Inertia::back()` ignores cross-origin referrers. [#1012](https://github.com/laravel/rust-framework/pull/1012)
