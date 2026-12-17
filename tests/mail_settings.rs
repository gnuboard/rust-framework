//! Changing the mail configuration while the application runs, and mailers made for one email.

use std::sync::{Arc, Mutex};

use laravel::Application;
use laravel::config::Env;
use laravel::config::mail::{Mail, MailerConfig, Mailgun, Resend, Ses, Smtp};
use laravel::crypt::{Cipher, Encrypter};
use laravel::foundation::ApplicationBuilder;
use laravel::http::client;
use laravel::mail::{self, Address, Email, MailerDefinition, Message, SentMessage, Transport};
use serde_json::{Value, json};
use tokio::sync::Notify;

fn configure() -> ApplicationBuilder {
    Application::configure()
        .replace_env(Env::from_iter([
            ("APP_NAME", "Acme"),
            ("MAIL_FROM_ADDRESS", "orders@acme.test"),
        ]))
        .with_config(|config, _| {
            config.app.key = Some(Encrypter::generate_key(Cipher::Aes256Cbc));
            config.mail.add_mailer("resend", Resend::new("re_old"));
            config
                .mail
                .add_mailer("resilient", MailerConfig::failover(["resend", "log"]));
            config.mail.default = "resend".into();
        })
}

fn resend() -> client::HttpFake {
    client::fake().with("api.resend.com/*", client::response().json(json!({ "id": "re_1" })))
}

/// The API key and the sender of each email that Resend received.
fn received(http: &client::HttpFake) -> Vec<(String, String)> {
    http.sent()
        .iter()
        .map(|request| {
            let key = request.header("authorization").unwrap().to_owned();
            let body: Value = request.json().unwrap();
            (key, body["from"].as_str().unwrap().to_owned())
        })
        .collect()
}

fn message() -> Message {
    Message::new().subject("Hi").text("Hi")
}

#[tokio::test]
async fn changed_settings_send_the_next_email_also_through_a_failover_mailer() {
    let app = configure().create();

    app.scope(async || {
        let http = resend();
        for mailer in ["resend", "resilient"] {
            mail::mailer(mailer)
                .to("taylor@laravel.com")
                .send(message())
                .await
                .unwrap();
        }

        mail::manager()
            .configure(|mail| {
                mail.add_mailer("resend", Resend::new("re_new"));
                mail.add_mailer("backup", MailerConfig::Log);
                mail.from = Address::new("sales@acme.test");
                mail.default = "resilient".into();
            })
            .unwrap();
        mail::to("taylor@laravel.com").send(message()).await.unwrap();
        mail::mailer("resend")
            .to("taylor@laravel.com")
            .send(message())
            .await
            .unwrap();

        let received = received(&http);
        assert_eq!(received.len(), 4);
        for (key, from) in &received[..2] {
            assert_eq!(key, "Bearer re_old");
            assert!(from.contains("orders@acme.test"), "{from}");
        }
        for (key, from) in &received[2..] {
            assert_eq!(key, "Bearer re_new");
            assert!(from.contains("sales@acme.test"), "{from}");
        }
        assert_eq!(mail::render(message()).unwrap().from().email(), "sales@acme.test");

        let manager = mail::manager();
        assert_eq!(manager.default_mailer(), "resilient");
        assert!(manager.mailers().any(|name| name == "backup"));
        assert_eq!(manager.config().from, Address::new("sales@acme.test"));
        assert_eq!(laravel::config().mail.from.email(), "orders@acme.test");

        // Choosing another default keeps the other changes...
        manager.set_default_mailer("backup").unwrap();
        assert_eq!(manager.config().from.email(), "sales@acme.test");
    })
    .await;
}

#[derive(Debug)]
struct Inbox(&'static str);

/// Records the mailer and the inbox of each email, and holds an email to the `slow` inbox until
/// the test releases it.
#[derive(Clone, Default)]
struct Post {
    sent: Arc<Mutex<Vec<String>>>,
    made: Arc<Mutex<Vec<String>>>,
    started: Arc<Notify>,
    release: Arc<Notify>,
}

struct Postman {
    inbox: &'static str,
    post: Post,
}

impl Transport for Postman {
    async fn send(&self, email: &Email) -> laravel::Result<SentMessage> {
        if self.inbox == "slow" {
            self.post.started.notify_one();
            self.post.release.notified().await;
        }
        self.post
            .sent
            .lock()
            .unwrap()
            .push(format!("{} from {}", self.inbox, email.from().email()));

        Ok(SentMessage::default())
    }
}

fn postal(post: &Post) -> Application {
    let post = post.clone();

    configure()
        .with_config(|config, _| {
            config
                .mail
                .add_mailer("post", MailerConfig::custom("post").settings(Inbox("slow")));
            config.mail.default = "post".into();
        })
        .with_services(move |app| {
            app.mail().extend("post", move |_app, definition: MailerDefinition| {
                let post = post.clone();
                async move {
                    let inbox = definition.settings::<Inbox>()?.0;
                    post.made.lock().unwrap().push(format!("{} {inbox}", definition.name()));
                    Ok(Postman { inbox, post })
                }
            });
        })
        .create()
}

#[tokio::test]
async fn an_email_being_sent_finishes_with_the_settings_it_started_with() {
    let post = Post::default();

    postal(&post)
        .scope(async || {
            let slow = async { mail::to("taylor@laravel.com").send(message()).await.unwrap() };
            let change = async {
                post.started.notified().await;
                mail::manager()
                    .configure(|mail| {
                        mail.add_mailer("post", MailerConfig::custom("post").settings(Inbox("fast")));
                        mail.from = Address::new("sales@acme.test");
                    })
                    .unwrap();
                mail::to("taylor@laravel.com").send(message()).await.unwrap();
                post.release.notify_one();
            };
            tokio::join!(slow, change);
        })
        .await;

    assert_eq!(
        *post.sent.lock().unwrap(),
        ["fast from sales@acme.test", "slow from orders@acme.test"]
    );
    assert_eq!(*post.made.lock().unwrap(), ["post slow", "post fast"]);
}

#[tokio::test]
async fn invalid_changes_fail_and_keep_the_old_settings() {
    type Change = fn(&mut Mail);
    let cases: [(Change, &str); 8] = [
        (
            |mail| mail.default = "missing".into(),
            "default mailer `missing` isn't defined",
        ),
        (
            |mail| {
                mail.add_mailer("postmark", MailerConfig::custom("postmark"));
            },
            "uses driver `postmark`, which isn't registered",
        ),
        (
            |mail| {
                mail.mailers.remove("resend");
                mail.default = "log".into();
            },
            "uses mailer `resend`, which isn't defined",
        ),
        (
            |mail| {
                mail.add_mailer("log", MailerConfig::failover(["resilient"]));
            },
            "fails over to itself",
        ),
        (
            |mail| mail.from = Address::new("not an address"),
            "the sender address `not an address` isn't a valid email address",
        ),
        (
            |mail| mail.from = Address::new("sales@acme.test").with_name("Acme\r\nBcc: spy@acme.test"),
            "the sender display name",
        ),
        (
            |mail| {
                mail.add_mailer("smtp", Smtp::new("smtp.acme.test", 587).scheme("tls"));
            },
            "mailer `smtp` uses the scheme `tls`, which must be `smtp` or `smtps`",
        ),
        (
            |mail| mail.queue_connection = Some("missing".into()),
            "mail queue connection `missing` isn't configured",
        ),
    ];
    let app = configure().create();

    app.scope(async || {
        let http = resend();
        for (change, message) in cases {
            let error = mail::manager()
                .configure(|mail| {
                    // The valid part of a change doesn't apply either...
                    mail.add_mailer("resend", Resend::new("re_new"));
                    change(mail);
                })
                .unwrap_err()
                .to_string();
            assert!(error.contains(message), "{error:?} doesn't contain {message:?}");
        }

        assert_eq!(mail::manager().default_mailer(), "resend");
        mail::to("taylor@laravel.com").send(self::message()).await.unwrap();
        let received = received(&http);
        assert_eq!(received[0].0, "Bearer re_old");
        assert!(received[0].1.contains("orders@acme.test"), "{received:?}");
    })
    .await;
}

#[tokio::test]
async fn settings_that_were_already_there_dont_stop_a_change() {
    let app = configure()
        .with_config(|config, _| {
            config
                .mail
                .add_mailer("smtp", Smtp::new("smtp.acme.test", 587).scheme("tls"));
            config.mail.from = Address::new("");
        })
        .create();

    app.scope(async || {
        mail::manager()
            .configure(|mail| {
                mail.add_mailer("resend", Resend::new("re_new"));
            })
            .unwrap();

        // ...and the mistyped scheme fails each send, before the mailer connects.
        let error = mail::mailer("smtp")
            .from("orders@acme.test")
            .to("taylor@laravel.com")
            .send(message())
            .await
            .unwrap_err();
        assert!(error.to_string().contains("uses the scheme `tls`"), "{error}");
    })
    .await;
}

#[tokio::test]
async fn a_mailer_for_one_email_leaves_other_email_alone() {
    let app = configure().create();

    app.scope(async || {
        let http = resend();
        let (draft, other) = tokio::join!(
            mail::build(Resend::new("re_draft"))
                .from(("draft@acme.test", "Draft"))
                .to("taylor@laravel.com")
                .send(message())
                .into_future(),
            mail::to("taylor@laravel.com").send(message()).into_future(),
        );
        draft.unwrap();
        other.unwrap();

        let mut both = received(&http);
        both.sort();
        assert_eq!(both[0].0, "Bearer re_draft");
        assert!(both[0].1.contains("draft@acme.test"), "{both:?}");
        assert_eq!(both[1].0, "Bearer re_old");
        assert!(both[1].1.contains("orders@acme.test"), "{both:?}");

        // Without a sender of its own, the email comes from the application's...
        mail::build(Resend::new("re_draft"))
            .to("taylor@laravel.com")
            .send(message())
            .await
            .unwrap();
        assert!(received(&http)[2].1.contains("orders@acme.test"));
        // ...and a message's own sender wins over both.
        mail::build(Resend::new("re_draft"))
            .from("draft@acme.test")
            .to("taylor@laravel.com")
            .send(message().from("billing@acme.test"))
            .await
            .unwrap();
        assert!(received(&http)[3].1.contains("billing@acme.test"));

        let manager = mail::manager();
        assert_eq!(manager.default_mailer(), "resend");
        assert!(!manager.mailers().any(|name| name == "ondemand"));
        assert!(manager.config().from.email() == "orders@acme.test");
    })
    .await;
}

#[tokio::test]
async fn a_mailer_for_one_email_may_use_a_custom_driver_or_fail_over() {
    let post = Post::default();

    postal(&post)
        .scope(async || {
            let http = resend();
            mail::build(MailerConfig::custom("post").settings(Inbox("trial")))
                .to("taylor@laravel.com")
                .send(message())
                .await
                .unwrap();
            mail::build(MailerConfig::failover(["resend"]))
                .to("taylor@laravel.com")
                .send(message())
                .await
                .unwrap();
            assert_eq!(received(&http)[0].0, "Bearer re_old");
        })
        .await;

    assert_eq!(*post.made.lock().unwrap(), ["ondemand trial"]);
    assert_eq!(*post.sent.lock().unwrap(), ["trial from orders@acme.test"]);
}

#[tokio::test]
async fn a_mailer_for_one_email_needs_valid_settings_and_cant_queue() {
    let app = configure().create();

    app.scope(async || {
        let cases: [(MailerConfig, &str); 4] = [
            (
                MailerConfig::custom("postmark").into(),
                "uses driver `postmark`, which isn't registered",
            ),
            (MailerConfig::failover(["missing"]), "mailer `missing` isn't defined"),
            (
                MailerConfig::failover(Vec::<String>::new()),
                "failover mailer `ondemand` has no mailers",
            ),
            (
                Smtp::new("smtp.acme.test", 587).scheme("ssl").into(),
                "uses the scheme `ssl`",
            ),
        ];
        for (config, message) in cases {
            let error = mail::build(config)
                .to("taylor@laravel.com")
                .send(self::message())
                .await
                .unwrap_err()
                .to_string();
            assert!(error.contains(message), "{error:?} doesn't contain {message:?}");
        }

        let error = mail::build(Resend::new("re_draft"))
            .to("taylor@laravel.com")
            .queue(message())
            .await
            .unwrap_err()
            .to_string();
        assert!(error.contains("can't be queued"), "{error}");

        let secretive: [MailerConfig; 4] = [
            Smtp::new("smtp.acme.test", 587).credentials("mailer", "s3cret").into(),
            Mailgun::new("mg.acme.test", "s3cret").into(),
            Ses::default().credentials("AKIA", "s3cret").into(),
            Resend::new("s3cret").into(),
        ];
        for config in secretive {
            let pending = mail::build(config);
            assert!(!format!("{pending:?}").contains("s3cret"), "{pending:?}");
        }

        let fake = mail::fake();
        mail::build(Resend::new("re_draft"))
            .from("draft@acme.test")
            .to("taylor@laravel.com")
            .send(message())
            .await
            .unwrap();
        fake.assert_sent_where::<Message>(|sent| sent.from().email() == "draft@acme.test");
    })
    .await;
}
