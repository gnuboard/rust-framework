//! Outgoing requests through HTTP and SOCKS proxies, against proxies the tests run themselves.

use std::net::{Ipv4Addr, Ipv6Addr};
use std::sync::{Arc, Mutex};

use axum::routing::get;
use laravel::Application;
use laravel::config::Env;
use laravel::http::client::{self, Client, Error};
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::{TcpListener, TcpStream};

use crate::http_client::serve;

/// What a client asked a proxy for: the protocol, the destination as the client named it, and the
/// username and secret it gave.
#[derive(Debug, Clone, PartialEq, Eq)]
struct Asked {
    protocol: &'static str,
    destination: String,
    credentials: Option<(String, String)>,
}

struct Proxy {
    port: u16,
    asked: Arc<Mutex<Vec<Asked>>>,
}

impl Proxy {
    /// A SOCKS4, SOCKS4a, and SOCKS5 proxy that connects every request to this machine, whatever
    /// host it names. With `expected`, it refuses SOCKS5 clients that don't give that secret.
    async fn start(expected: Option<&'static str>) -> Self {
        let listener = TcpListener::bind((Ipv4Addr::LOCALHOST, 0)).await.unwrap();
        let port = listener.local_addr().unwrap().port();
        let asked: Arc<Mutex<Vec<Asked>>> = Arc::default();
        let recorded = Arc::clone(&asked);
        tokio::spawn(async move {
            while let Ok((client, _)) = listener.accept().await {
                let recorded = Arc::clone(&recorded);
                tokio::spawn(async move {
                    // A client that hangs up ends its own connection alone...
                    let _ = answer(client, expected, &recorded).await;
                });
            }
        });

        Self { port, asked }
    }

    fn asked(&self) -> Vec<Asked> {
        self.asked.lock().unwrap().clone()
    }
}

async fn read<const N: usize>(client: &mut TcpStream) -> std::io::Result<[u8; N]> {
    let mut bytes = [0; N];
    client.read_exact(&mut bytes).await?;

    Ok(bytes)
}

/// Text that follows a byte with its length.
async fn read_text(client: &mut TcpStream) -> std::io::Result<String> {
    let mut bytes = vec![0; usize::from(client.read_u8().await?)];
    client.read_exact(&mut bytes).await?;

    Ok(String::from_utf8(bytes).unwrap())
}

/// Text that ends with a zero byte.
async fn read_until_zero(client: &mut TcpStream) -> std::io::Result<String> {
    let mut bytes = Vec::new();
    loop {
        match client.read_u8().await? {
            0 => return Ok(String::from_utf8(bytes).unwrap()),
            byte => bytes.push(byte),
        }
    }
}

async fn answer(
    mut client: TcpStream,
    expected: Option<&'static str>,
    recorded: &Mutex<Vec<Asked>>,
) -> std::io::Result<()> {
    let version = client.read_u8().await?;
    let negotiated = if version == 4 {
        Some(socks4(&mut client).await?)
    } else {
        socks5(&mut client, expected).await?
    };
    let Some((asked, port)) = negotiated else {
        return Ok(());
    };
    recorded.lock().unwrap().push(asked);

    let mut server = TcpStream::connect((Ipv4Addr::LOCALHOST, port)).await?;
    let connected: &[u8] = if version == 4 {
        &[0, 90, 0, 0, 0, 0, 0, 0]
    } else {
        &[5, 0, 0, 1, 0, 0, 0, 0, 0, 0]
    };
    client.write_all(connected).await?;
    tokio::io::copy_bidirectional(&mut client, &mut server).await?;

    Ok(())
}

async fn socks4(client: &mut TcpStream) -> std::io::Result<(Asked, u16)> {
    let [_command, high, low] = read(client).await?;
    let ip: [u8; 4] = read(client).await?;
    let user = read_until_zero(client).await?;
    let (protocol, destination) = match ip {
        [0, 0, 0, last] if last != 0 => ("socks4a", read_until_zero(client).await?),
        ip => ("socks4", Ipv4Addr::from(ip).to_string()),
    };
    let asked = Asked {
        protocol,
        destination,
        credentials: (!user.is_empty()).then(|| (user, String::new())),
    };

    Ok((asked, u16::from_be_bytes([high, low])))
}

async fn socks5(client: &mut TcpStream, expected: Option<&'static str>) -> std::io::Result<Option<(Asked, u16)>> {
    let mut methods = vec![0; usize::from(client.read_u8().await?)];
    client.read_exact(&mut methods).await?;
    let method = if expected.is_some() { 2 } else { 0 };
    if !methods.contains(&method) {
        client.write_all(&[5, 0xFF]).await?;
        return Ok(None);
    }
    client.write_all(&[5, method]).await?;

    let mut credentials = None;
    if let Some(expected) = expected {
        let _version = client.read_u8().await?;
        let user = read_text(client).await?;
        let given = read_text(client).await?;
        let refused = given != expected;
        client.write_all(&[1, u8::from(refused)]).await?;
        if refused {
            return Ok(None);
        }
        credentials = Some((user, given));
    }

    let [_version, _command, _reserved, kind] = read(client).await?;
    let (protocol, destination) = match kind {
        1 => ("socks5", Ipv4Addr::from(read::<4>(client).await?).to_string()),
        4 => ("socks5", Ipv6Addr::from(read::<16>(client).await?).to_string()),
        _ => ("socks5h", read_text(client).await?),
    };
    let asked = Asked {
        protocol,
        destination,
        credentials,
    };

    Ok(Some((asked, client.read_u16().await?)))
}

/// The port of a server on this machine that answers `/`.
async fn server() -> String {
    let url = serve(axum::Router::new().route("/", get(|| async { "answered" }))).await;

    url.rsplit_once(':').unwrap().1.to_owned()
}

fn application() -> Application {
    Application::configure().replace_env(Env::default()).create()
}

/// The error's messages and `Debug` output, down to its first cause.
fn everything_said(error: &Error) -> String {
    let mut said = vec![format!("{error} {error:?}")];
    let mut source = std::error::Error::source(error);
    while let Some(cause) = source {
        said.push(format!("{cause} {cause:?}"));
        source = cause.source();
    }

    said.join("\n")
}

#[tokio::test]
async fn socks_proxies_look_up_names_themselves_when_the_scheme_says_so() {
    let port = server().await;
    let proxy = Proxy::start(None).await;
    application()
        .scope(async || {
            // Only the proxy knows `only-the-proxy.test`, which no DNS server has...
            for (scheme, host) in [
                ("socks4", "127.0.0.1"),
                ("socks4a", "only-the-proxy.test"),
                ("socks5", "127.0.0.1"),
                ("socks5h", "only-the-proxy.test"),
            ] {
                let client = Client::new().proxy(&format!("{scheme}://127.0.0.1:{}", proxy.port), &[]);
                let response = client.get(format!("http://{host}:{port}/")).await.unwrap();

                assert_eq!(response.text(), "answered");
                assert_eq!(
                    proxy.asked().last(),
                    Some(&Asked {
                        protocol: scheme,
                        destination: host.to_owned(),
                        credentials: None,
                    })
                );
            }

            // ...while `socks5` sends the proxy an address rather than the name.
            let client = Client::new().proxy(&format!("socks5://127.0.0.1:{}", proxy.port), &[]);
            client.get(format!("http://localhost:{port}/")).await.unwrap();
            let last = proxy.asked().pop().unwrap();
            assert_eq!(last.protocol, "socks5");
            assert_ne!(last.destination, "localhost");
        })
        .await;
}

#[tokio::test]
async fn socks5_proxies_get_the_decoded_credentials() {
    let port = server().await;
    let proxy = Proxy::start(Some("w@rd:1")).await;
    application()
        .scope(async || {
            let url = format!("socks5h://user:w%40rd%3A1@127.0.0.1:{}", proxy.port);
            let response = client::get(format!("http://inner.test:{port}/"))
                .proxy(&url, &[])
                .await
                .unwrap();

            assert_eq!(response.text(), "answered");
            assert_eq!(
                proxy.asked()[0].credentials,
                Some(("user".to_owned(), "w@rd:1".to_owned()))
            );
        })
        .await;
}

#[tokio::test]
async fn failures_never_name_the_proxys_credentials() {
    let proxy = Proxy::start(Some("another")).await;
    application()
        .scope(async || {
            let unreachable = TcpListener::bind((Ipv4Addr::LOCALHOST, 0)).await.unwrap();
            let closed = unreachable.local_addr().unwrap().port();
            drop(unreachable);

            for url in [
                format!("socks5h://hidden-user:hidden-word@127.0.0.1:{}", proxy.port),
                format!("socks5://hidden-user:hidden-word@127.0.0.1:{closed}"),
                format!("http://hidden-user:hidden-word@127.0.0.1:{closed}"),
            ] {
                let client = Client::new().proxy(&url, &[]);
                let request = client.get("http://127.0.0.1:9/");
                let shown = format!("{client:?} {request:?}");
                let error = request.await.unwrap_err();

                assert!(matches!(error, Error::Connection(_)), "{error:?}");
                let said = format!("{shown}\n{}", everything_said(&error));
                assert!(!said.contains("hidden"), "{said}");
            }
            assert!(proxy.asked().is_empty());
        })
        .await;
}

#[tokio::test]
async fn a_proxy_url_that_cant_be_used_fails_requests_instead_of_skipping_the_proxy() {
    let port = server().await;
    application()
        .scope(async || {
            for url in [
                "",
                "127.0.0.1:1080",
                "ftp://hidden-user:hidden-word@127.0.0.1",
                "socks6://hidden-user:hidden-word@127.0.0.1",
                "socks5://",
                "socks5:hidden",
                "http://hidden-user:hidden-word@127.0.0.1:port",
            ] {
                let shared = Client::new().proxy(url, &[]).get(format!("http://127.0.0.1:{port}/"));
                let single = client::get(format!("http://127.0.0.1:{port}/")).proxy(url, &[]);
                for request in [shared, single] {
                    let error = request.await.unwrap_err();

                    assert!(matches!(error, Error::Invalid(_)), "`{url}`: {error:?}");
                    let said = everything_said(&error);
                    assert!(said.contains("proxy's URL") && !said.contains("hidden"), "{said}");
                }
            }
        })
        .await;
}

#[tokio::test]
async fn excepted_hosts_skip_the_proxy_and_the_last_proxy_wins() {
    let port = server().await;
    let first = Proxy::start(None).await;
    let last = Proxy::start(None).await;
    let url = |proxy: &Proxy| format!("socks5h://127.0.0.1:{}", proxy.port);
    application()
        .scope(async || {
            let client = Client::new()
                .proxy(&url(&first), &[])
                .proxy(&url(&last), &["localhost", "127.0.0.1"]);

            let direct = client.get(format!("http://127.0.0.1:{port}/")).await.unwrap();
            assert_eq!(direct.text(), "answered");
            assert!(last.asked().is_empty());

            client.get(format!("http://inner.test:{port}/")).await.unwrap();
            assert_eq!(last.asked().len(), 1);
            assert!(first.asked().is_empty());

            // A request's own proxy takes the place of the client's...
            client
                .get(format!("http://inner.test:{port}/"))
                .proxy(&url(&first), &[])
                .await
                .unwrap();
            assert_eq!((first.asked().len(), last.asked().len()), (1, 1));
        })
        .await;
}
