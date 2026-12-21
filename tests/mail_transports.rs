//! The `smtp` and `mailgun` mail transports, against a server in the test and a faked HTTP client.

use base64::Engine;
use base64::engine::general_purpose::STANDARD;
use laravel::Application;
use laravel::config::Env;
use laravel::config::mail::{Mail, MailerConfig, Mailgun, Smtp};
use laravel::crypt::{Cipher, Encrypter};
use laravel::http::client;
use laravel::mail::{self, Message};
use serde_json::json;
use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader};
use tokio::net::TcpListener;
use tokio::task::JoinHandle;

/// How a server in a test answers.
#[derive(Clone, Copy, Default)]
struct Script {
    /// The line the server lists its login mechanisms on, if it accepts a login.
    auth: Option<&'static str>,
    /// The reply to each `RCPT TO`.
    recipient: Option<&'static str>,
}

/// Starts an SMTP server that handles one connection, and returns its port and the lines it will
/// have received when the connection closes.
async fn smtp_server(script: Script) -> (u16, JoinHandle<Vec<String>>) {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let port = listener.local_addr().unwrap().port();

    let received = tokio::spawn(async move {
        let (stream, _) = listener.accept().await.unwrap();
        let (read, mut write) = stream.into_split();
        let mut lines = BufReader::new(read).lines();
        let mut received = Vec::new();
        let mut reading_message = false;
        let mut credentials_left = 0;

        write.write_all(b"220 mail.test ESMTP\r\n").await.unwrap();
        while let Some(line) = lines.next_line().await.unwrap() {
            received.push(line.clone());
            let reply = if reading_message {
                if line != "." {
                    continue;
                }
                reading_message = false;
                "250 2.0.0 Ok: queued as 4F2A1\r\n".to_owned()
            } else if credentials_left > 0 {
                credentials_left -= 1;
                if credentials_left > 0 {
                    "334 UGFzc3dvcmQ6\r\n".to_owned()
                } else {
                    "235 2.7.0 Authentication successful\r\n".to_owned()
                }
            } else if line.starts_with("EHLO") {
                match script.auth {
                    Some(auth) => format!("250-mail.test\r\n250-{auth}\r\n250 SIZE 10240000\r\n"),
                    None => "250-mail.test\r\n250 SIZE 10240000\r\n".to_owned(),
                }
            } else if line == "AUTH LOGIN" {
                credentials_left = 2;
                "334 VXNlcm5hbWU6\r\n".to_owned()
            } else if line.starts_with("AUTH PLAIN") {
                "235 2.7.0 Authentication successful\r\n".to_owned()
            } else if line.starts_with("RCPT TO") {
                format!("{}\r\n", script.recipient.unwrap_or("250 2.1.5 Ok"))
            } else if line == "DATA" {
                reading_message = true;
                "354 End data with <CR><LF>.<CR><LF>\r\n".to_owned()
            } else if line == "QUIT" {
                write.write_all(b"221 2.0.0 Bye\r\n").await.unwrap();
                break;
            } else {
                "250 2.1.0 Ok\r\n".to_owned()
            };
            write.write_all(reply.as_bytes()).await.unwrap();
        }

        received
    });

    (port, received)
}

fn app(configure: impl FnOnce(&mut Mail) + 'static) -> Application {
    Application::configure()
        .replace_env(Env::from_iter([
            ("APP_NAME", "Acme"),
            ("MAIL_FROM_ADDRESS", "orders@acme.test"),
        ]))
        .with_config(move |config, _| {
            config.app.key = Some(Encrypter::generate_key(Cipher::Aes256Cbc));
            configure(&mut config.mail);
        })
        .create()
}

fn smtp_app(smtp: Smtp) -> Application {
    app(move |mail| {
        mail.add_mailer("smtp", smtp);
        mail.default = "smtp".into();
    })
}

fn message() -> Message {
    Message::new()
        .subject("Your invoice")
        .text("Thanks!\r\n.A line that starts with a dot\r\nBye")
}

#[tokio::test]
async fn smtp_logs_in_and_hands_the_server_the_envelope_and_the_message() {
    let (port, received) = smtp_server(Script {
        auth: Some("AUTH LOGIN PLAIN"),
        ..Script::default()
    })
    .await;
    let app = smtp_app(
        Smtp::new("127.0.0.1", port)
            .credentials("mailer", "s3cret")
            .local_domain("acme.test"),
    );

    app.scope(async || {
        mail::to("taylor@laravel.com")
            .cc("jess@laravel.com")
            .bcc("audit@acme.test")
            .send(message())
            .await
            .expect("the server accepts the email");
    })
    .await;

    let received = received.await.unwrap();
    let commands: Vec<&str> = received.iter().map(String::as_str).take(8).collect();
    assert_eq!(
        commands,
        [
            "EHLO acme.test",
            "AUTH LOGIN",
            &STANDARD.encode("mailer"),
            &STANDARD.encode("s3cret"),
            "MAIL FROM:<orders@acme.test>",
            "RCPT TO:<taylor@laravel.com>",
            "RCPT TO:<jess@laravel.com>",
            "RCPT TO:<audit@acme.test>",
        ]
    );
    assert_eq!(received[8], "DATA");
    assert_eq!(received.last().map(String::as_str), Some("QUIT"));

    let message = &received[9..received.len() - 2];
    assert!(
        message.iter().any(|line| line == "Subject: Your invoice"),
        "{message:?}"
    );
    assert!(
        message
            .iter()
            .any(|line| line.starts_with("To: ") && line.contains("taylor@laravel.com"))
    );
    // The blind copy is in the envelope alone, and a leading dot is doubled on the way...
    assert!(
        !message.iter().any(|line| line.contains("audit@acme.test")),
        "{message:?}"
    );
    assert!(
        message.iter().any(|line| line == "..A line that starts with a dot"),
        "{message:?}"
    );
    assert_eq!(received[received.len() - 2], ".");
}

#[tokio::test]
async fn smtp_logs_in_with_plain_when_the_server_offers_only_that() {
    let (port, received) = smtp_server(Script {
        auth: Some("AUTH=PLAIN"),
        ..Script::default()
    })
    .await;
    let app = smtp_app(Smtp::new("127.0.0.1", port).credentials("mailer", "s3cret"));

    app.scope(async || {
        mail::to("taylor@laravel.com").send(message()).await.unwrap();
    })
    .await;

    let received = received.await.unwrap();
    assert_eq!(received[0], "EHLO [127.0.0.1]");
    assert_eq!(
        received[1],
        format!("AUTH PLAIN {}", STANDARD.encode("\0mailer\0s3cret"))
    );
    assert_eq!(received[2], "MAIL FROM:<orders@acme.test>");
}

#[tokio::test]
async fn smtp_sends_without_a_login_when_the_mailer_has_no_username() {
    let (port, received) = smtp_server(Script::default()).await;
    let app = smtp_app(Smtp::new("127.0.0.1", port));

    app.scope(async || {
        mail::to("taylor@laravel.com").send(message()).await.unwrap();
    })
    .await;

    let received = received.await.unwrap();
    assert_eq!(received[1], "MAIL FROM:<orders@acme.test>");
}

#[tokio::test]
async fn smtp_settings_can_be_tried_before_they_are_saved() {
    let (port, received) = smtp_server(Script {
        auth: Some("AUTH PLAIN"),
        ..Script::default()
    })
    .await;

    // The default mailer logs email, and stays that way...
    app(|_| {})
        .scope(async || {
            mail::build(Smtp::new("127.0.0.1", port).credentials("trial", "s3cret"))
                .from("draft@acme.test")
                .to("taylor@laravel.com")
                .send(message())
                .await
                .unwrap();
            assert_eq!(mail::manager().default_mailer(), "log");
        })
        .await;

    let received = received.await.unwrap();
    assert_eq!(
        received[1],
        format!("AUTH PLAIN {}", STANDARD.encode("\0trial\0s3cret"))
    );
    assert_eq!(received[2], "MAIL FROM:<draft@acme.test>");
}

#[tokio::test]
async fn smtp_reports_what_the_server_refused() {
    let (port, received) = smtp_server(Script {
        recipient: Some("550 5.1.1 No such user here"),
        ..Script::default()
    })
    .await;
    let app = smtp_app(Smtp::new("127.0.0.1", port));

    app.scope(async || {
        let error = mail::to("nobody@laravel.com").send(message()).await.unwrap_err();
        let error = error.to_string();
        assert!(error.contains("RCPT"), "{error}");
        assert!(error.contains("550 5.1.1 No such user here"), "{error}");
    })
    .await;
    drop(app);

    assert!(!received.await.unwrap().iter().any(|line| line == "DATA"));
}

#[tokio::test]
async fn smtp_fails_when_the_server_cant_be_reached() {
    // Nothing listens on the port once the listener is gone...
    let unused = TcpListener::bind("127.0.0.1:0")
        .await
        .unwrap()
        .local_addr()
        .unwrap()
        .port();
    smtp_app(Smtp::new("127.0.0.1", unused))
        .scope(async || {
            let error = mail::to("taylor@laravel.com").send(message()).await.unwrap_err();
            assert!(error.to_string().contains("couldn't be reached"), "{error}");
        })
        .await;
}

#[tokio::test]
async fn smtp_sends_without_a_login_when_the_server_takes_none() {
    // As PHP Laravel's Symfony transport does, the username is left unused and a warning logged...
    let (port, received) = smtp_server(Script::default()).await;
    smtp_app(Smtp::new("127.0.0.1", port).credentials("mailer", "s3cret"))
        .scope(async || {
            mail::to("taylor@laravel.com").send(message()).await.unwrap();
        })
        .await;

    let received = received.await.unwrap();
    assert_eq!(received[0], "EHLO [127.0.0.1]");
    assert_eq!(received[1], "MAIL FROM:<orders@acme.test>");
    assert!(!received.iter().any(|line| line.starts_with("AUTH")), "{received:?}");
}

#[tokio::test]
async fn mailgun_receives_the_recipients_and_the_message_as_mime() {
    let app = app(|mail| {
        mail.add_mailer("mailgun", Mailgun::new("mg.acme.test", "key-123"));
        mail.default = "mailgun".into();
    });

    app.scope(async || {
        let http = client::fake().with(
            "api.mailgun.net/v3/mg.acme.test/messages.mime",
            client::response().json(json!({ "id": "<20261213.1@mg.acme.test>", "message": "Queued. Thank you." })),
        );

        let sent = mail::to("taylor@laravel.com")
            .bcc("audit@acme.test")
            .send(message().tag("category", "invoice"))
            .await
            .expect("Mailgun accepts the email");

        assert_eq!(sent.id(), Some("<20261213.1@mg.acme.test>"));
        let request = &http.sent()[0];
        assert_eq!(
            request.header("authorization"),
            Some(format!("Basic {}", STANDARD.encode("api:key-123")).as_str())
        );
        let fields = request.data();
        assert_eq!(fields["to"], "taylor@laravel.com,audit@acme.test", "{fields}");
        assert_eq!(fields["o:tag"], "invoice", "{fields}");
        assert!(request.has_file("message", "message.mime"));
        let mime = String::from_utf8_lossy(request.files()[0].contents());
        assert!(mime.contains("Subject: Your invoice"), "{mime}");
        assert!(!mime.contains("audit@acme.test"), "{mime}");
    })
    .await;
}

#[tokio::test]
async fn mailgun_rejections_report_its_message_and_a_missing_key_fails_the_send() {
    let app = app(|mail| {
        mail.add_mailer(
            "mailgun",
            Mailgun::new("mg.acme.test", "key-123").endpoint("api.eu.mailgun.net"),
        );
        mail.add_mailer("keyless", Mailgun::new("mg.acme.test", ""));
        mail.default = "mailgun".into();
    });

    app.scope(async || {
        let http = client::fake().with(
            "api.eu.mailgun.net/*",
            client::response().status(401).json(json!({ "message": "Forbidden" })),
        );

        let error = mail::to("taylor@laravel.com").send(message()).await.unwrap_err();
        assert!(
            error
                .to_string()
                .contains("Mailgun rejected the email with HTTP 401: Forbidden"),
            "{error}"
        );
        http.assert_sent_count(1);

        let error = mail::mailer("keyless")
            .to("taylor@laravel.com")
            .send(message())
            .await
            .unwrap_err();
        assert!(error.to_string().contains("MAILGUN_SECRET"), "{error}");
        http.assert_sent_count(1);
    })
    .await;
}

#[tokio::test]
async fn the_smtp_and_mailgun_mailers_are_defined_from_the_environment() {
    let app = Application::configure()
        .replace_env(Env::from_iter([
            ("APP_URL", "https://shop.acme.test"),
            ("MAIL_HOST", "smtp.acme.test"),
            ("MAIL_PORT", "465"),
            ("MAIL_USERNAME", "mailer"),
            ("MAIL_PASSWORD", "s3cret"),
            ("MAILGUN_DOMAIN", "mg.acme.test"),
            ("MAILGUN_SECRET", "key-123"),
        ]))
        .create();

    let mail = &app.config().mail;
    let Some(MailerConfig::Smtp(smtp)) = mail.mailers.get("smtp") else {
        panic!("the smtp mailer is defined");
    };
    assert_eq!((smtp.host.as_str(), smtp.port), ("smtp.acme.test", 465));
    assert_eq!(smtp.local_domain.as_deref(), Some("shop.acme.test"));
    assert!(smtp.uses_implicit_tls());
    assert!(
        matches!(mail.mailers.get("mailgun"), Some(MailerConfig::Mailgun(mailgun)) if mailgun.domain == "mg.acme.test")
    );

    app.scope(async || {
        let manager = mail::manager();
        for name in ["smtp", "mailgun"] {
            manager.set_default_mailer(name).unwrap();
            assert_eq!(manager.default_mailer(), name);
        }
    })
    .await;
}
