//! Named log channels: the loggers that `laravel::logging::channel` returns.

use std::sync::{Arc, Mutex};

use laravel::Application;
use laravel::config::Env;
use laravel::config::logging::NamedChannel;
use laravel::container::Inject;
use laravel::logging::{self, Handler, Level, Logger, Record};
use laravel::testing::MakesHttpRequests;
use serde_json::json;

use crate::support::Lines;

/// The records a channel's handler received, as text.
#[derive(Clone, Default)]
struct Written(Arc<Mutex<Vec<String>>>);

impl Written {
    fn taken(&self) -> Vec<String> {
        std::mem::take(&mut self.0.lock().unwrap())
    }
}

struct WriteTo(Written);

impl Handler for WriteTo {
    async fn handle(&self, record: &Record) -> laravel::Result<bool> {
        // A handler may await, such as to write the record to a database...
        tokio::task::yield_now().await;
        self.0.0.lock().unwrap().push(format!(
            "{} {} {} {}",
            record.channel,
            record.level,
            record.message,
            serde_json::Value::Object(record.context.clone())
        ));

        Ok(false)
    }
}

fn app(written: &Written) -> Application {
    let written = written.clone();

    Application::configure()
        .replace_env(Env::default())
        .with_config(|config, _| {
            config
                .logging
                .add_channel("audit", NamedChannel::custom("memory").level(Level::Info))
                .add_channel("quiet", NamedChannel::null())
                .add_channel("orders", NamedChannel::stack())
                .add_channel("broken", NamedChannel::custom("unregistered"));
        })
        .with_services(move |app| {
            app.instance(written);
            app.log_channels().extend("memory", async |app, channel| {
                let written = app.resolve::<Written>().await?;
                let mut logger = Logger::new(channel.name());
                logger.push_handler(WriteTo(Written::clone(&written)));
                Ok(logger)
            });
            // A driver under a channel's own name defines the channel without configuration...
            app.log_channels().extend("activity", async |app, channel| {
                let written = app.resolve::<Written>().await?;
                let mut logger = Logger::new(channel.name());
                logger.push_handler(WriteTo(Written::clone(&written)));
                logger.push_processor(|mut record: Record| {
                    record.context.insert("ip".into(), json!("127.0.0.1"));
                    record
                });
                Ok(logger)
            });
        })
        .with_routing(|routing, _| {
            routing.api(|route| {
                route.post("/refunds", |written: Inject<Written>| async move {
                    logging::channel("audit")
                        .await?
                        .notice("order.refunded", json!({ "order_id": 42 }))
                        .await?;

                    Ok::<_, laravel::Error>(written.0.lock().unwrap().len().to_string())
                });
            });
        })
        .create()
}

#[tokio::test]
async fn a_custom_channel_writes_through_the_logger_its_driver_creates() {
    let written = Written::default();
    let app = app(&written);

    app.scope(async || {
        let audit = logging::channel("audit").await.unwrap();
        assert_eq!(audit.name(), "audit");
        // The channel's configured level is the lowest the logger writes...
        audit.debug("too quiet", ()).await.unwrap();
        audit.info("user.login", json!({ "user_id": 7 })).await.unwrap();
        audit.emergency("database.down", ()).await.unwrap();

        // Every use shares the one logger...
        assert!(Arc::ptr_eq(&audit, &logging::channel("audit").await.unwrap()));
    })
    .await;

    assert_eq!(
        written.taken(),
        [
            r#"audit info user.login {"user_id":7}"#,
            "audit emergency database.down {}"
        ]
    );

    // A handler has written the record by the time the write returns, in a request too...
    app.post("/api/refunds").await.assert_ok().assert_see("1");
    assert_eq!(written.taken(), [r#"audit notice order.refunded {"order_id":42}"#]);
}

#[tokio::test]
async fn a_driver_named_after_a_channel_defines_it() {
    let written = Written::default();
    let app = app(&written);

    app.scope(async || {
        logging::channel("activity")
            .await
            .unwrap()
            .info("post.created", json!({ "post_id": 3 }))
            .await
            .unwrap();
        assert_eq!(
            logging::manager().channels().collect::<Vec<_>>(),
            ["audit", "broken", "orders", "quiet"]
        );
    })
    .await;

    assert_eq!(
        written.taken(),
        [r#"activity info post.created {"post_id":3,"ip":"127.0.0.1"}"#]
    );
}

#[tokio::test]
async fn channels_that_arent_defined_or_whose_driver_is_missing_fail_when_used() {
    let app = app(&Written::default());

    app.scope(async || {
        let error = logging::channel("missing").await.unwrap_err().to_string();
        assert!(error.contains("log channel `missing` isn't defined"), "{error}");

        let error = logging::channel("broken").await.unwrap_err().to_string();
        assert!(
            error.contains("log channel `broken` uses driver `unregistered`, which isn't registered"),
            "{error}"
        );

        // The null channel takes records and drops them...
        let quiet = logging::channel("quiet").await.unwrap();
        quiet.error("nobody hears this", ()).await.unwrap();
        assert_eq!(quiet.handler_count(), 0);
    })
    .await;
}

#[tokio::test]
async fn a_logger_can_stand_in_for_a_channel() {
    let written = Written::default();
    let app = app(&written);

    app.scope(async || {
        let recorded = Written::default();
        let mut fake = Logger::new("audit");
        fake.push_handler(WriteTo(recorded.clone()));
        logging::manager().set("audit", fake);

        logging::channel("audit")
            .await
            .unwrap()
            .debug("seen", ())
            .await
            .unwrap();
        assert_eq!(recorded.taken(), ["audit debug seen {}"]);

        logging::manager().forget("audit");
        logging::channel("audit").await.unwrap().info("back", ()).await.unwrap();
        assert!(recorded.taken().is_empty());
    })
    .await;

    assert_eq!(written.taken(), ["audit info back {}"]);
}

#[tokio::test]
async fn a_stack_channel_writes_to_the_applications_log() {
    let (lines, _guard) = Lines::capture();
    let app = app(&Written::default());

    app.scope(async || {
        logging::channel("orders")
            .await
            .unwrap()
            .warning("order.delayed", json!({ "order_id": 9 }))
            .await
            .unwrap();
    })
    .await;

    let line = lines.find("order.delayed");
    assert_eq!(line["level"], "WARN");
    assert_eq!(line["target"], "laravel::logging");
    assert_eq!(line["fields"]["channel"], "orders");
    assert_eq!(line["fields"]["context"], r#"{"order_id":9}"#);
}
