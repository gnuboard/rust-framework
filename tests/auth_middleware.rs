//! The authentication middleware that PHP Laravel registers as `auth.basic`, `auth.session`, `can`,
//! `password.confirm`, and `guest`.

use std::sync::{Arc, Mutex, PoisonError};

use base64::Engine as _;
use base64::engine::general_purpose::STANDARD;
use laravel::auth::{
    Access, Auth, Authenticatable, AuthenticateSession, AuthenticateWithBasicAuth, Authorizable, Authorize,
    InvalidBasicCredentials, RedirectIfAuthenticated, RememberToken, RequirePassword, RequireVerifiedEmail,
    Unauthenticated, UserProvider, policy,
};
use laravel::hash::{self, PasswordHash};
use laravel::http::Request;
use laravel::testing::prelude::*;
use laravel::time::ToSpan;
use serde_json::json;

#[derive(Clone, Debug, Authenticatable)]
struct User {
    id: u64,
    email: String,
    password: Option<PasswordHash>,
    remember_token: Option<RememberToken>,
}

#[derive(Default)]
struct Users(Mutex<Vec<User>>);

impl Users {
    fn add(&self, email: &str, password: Option<PasswordHash>) -> User {
        let mut users = self.0.lock().unwrap_or_else(PoisonError::into_inner);
        let user = User {
            id: users.len() as u64 + 1,
            email: email.to_owned(),
            password,
            remember_token: None,
        };
        users.push(user.clone());
        user
    }

    fn update(&self, id: u64, update: impl FnOnce(&mut User)) {
        let mut users = self.0.lock().unwrap_or_else(PoisonError::into_inner);
        update(users.iter_mut().find(|user| user.id == id).expect("the user exists"));
    }
}

impl UserProvider for Users {
    type User = User;

    async fn find(&self, id: &u64) -> laravel::Result<Option<User>> {
        let users = self.0.lock().unwrap_or_else(PoisonError::into_inner);
        Ok(users.iter().find(|user| user.id == *id).cloned())
    }

    async fn find_for_login(&self, email: &str) -> laravel::Result<Option<User>> {
        let users = self.0.lock().unwrap_or_else(PoisonError::into_inner);
        Ok(users.iter().find(|user| user.email == email).cloned())
    }

    async fn update_password(&self, user: &User, password: &PasswordHash) -> laravel::Result<()> {
        self.update(user.id, |user| user.password = Some(password.clone()));
        Ok(())
    }

    async fn update_remember_token(&self, user: &User, token: &str) -> laravel::Result<()> {
        self.update(user.id, |user| user.remember_token = Some(token.into()));
        Ok(())
    }
}

struct Post {
    user_id: u64,
}

struct PostPolicy;

#[policy]
impl PostPolicy {
    pub fn create(user: &User) -> bool {
        user.email.starts_with("editor")
    }

    pub fn update(user: &User, post: &Post) -> Access {
        if user.id == post.user_id {
            Access::allow()
        } else {
            Access::deny("You do not own this post.")
        }
    }
}

async fn whoami(auth: Auth<User>) -> laravel::Result<String> {
    Ok(auth.user().await?.map_or_else(|| "guest".to_owned(), |user| user.email))
}

async fn log_in_by_email(
    auth: Auth<User>,
    users: laravel::container::Inject<Users>,
    request: Request,
) -> laravel::Result<String> {
    let email = request.route("email").unwrap_or_default().to_owned();
    let user = users.find_for_login(&email).await?.expect("the user exists");
    auth.login(&user).await?;

    Ok(user.email)
}

async fn confirm(request: Request) -> laravel::Result<&'static str> {
    request.session()?.password_confirmed();

    Ok("confirmed")
}

fn app(users: &Arc<Users>) -> Application {
    app_with(users, false)
}

/// The application, with the password check left to `AuthenticateSession` when `in_middleware`.
fn app_with(users: &Arc<Users>, in_middleware: bool) -> Application {
    let users = Arc::clone(users);

    Application::configure()
        .for_testing(env!("CARGO_MANIFEST_DIR"))
        .with_services(move |app| {
            app.instance_as(users);
        })
        .with_auth(move |auth, _| {
            auth.session::<Users>();
            if in_middleware {
                auth.check_password_changes_in_middleware();
            }
        })
        .with_routing(|routing, _| {
            routing.web(|route| {
                route.post("/sessions/{email}", log_in_by_email);
                route.get("/open", whoami);
                route.get("/basic", whoami).middleware(AuthenticateWithBasicAuth);
                route.get("/checked", whoami).middleware(AuthenticateSession);
                route
                    .get("/secure", || async { "secure" })
                    .middleware(RequirePassword::new().redirect_to("/confirm"));
                route
                    .post("/secure", || async { "secured" })
                    .middleware(RequirePassword::new().redirect_to("https://accounts.example.com/confirm"));
                route
                    .get("/locked", || async { "unlocked" })
                    .middleware(RequirePassword::new().timeout(1.minutes()));
                route.post("/confirm", confirm);
                route
                    .post("/posts", || async { "created" })
                    .middleware(Authorize::ability(PostPolicy::create));
                route
                    .put("/posts/{owner}", || async { "updated" })
                    .middleware(Authorize::using(|request| {
                        Box::pin(async move {
                            let post = Post {
                                user_id: request.route_as("owner")?,
                            };
                            match request.user::<User>().await? {
                                Some(user) => {
                                    user.authorize(PostPolicy::update, &post).await?;
                                    Ok(Access::allow())
                                }
                                None => Ok(Access::from(false)),
                            }
                        })
                    }));
                route
                    .get("/guests-only", || async { "welcome" })
                    .middleware(RedirectIfAuthenticated::to("/dashboard"));
                route
                    .get("/verified", || async { "verified" })
                    .middleware(RequireVerifiedEmail::for_guests_too().redirect_to("/verify-email"));
                route
                    .get("/verified-or-403", || async { "verified" })
                    .middleware(RequireVerifiedEmail::for_guests_too());
            });
        })
        .create()
}

/// An application with Taylor's account, whose password is `secret-password`.
async fn with_taylor() -> (Application, Arc<Users>, User) {
    let users = Arc::new(Users::default());
    let app = app(&users);
    let password = app.scope(async || hash::make("secret-password").await).await.unwrap();
    let taylor = users.add("taylor@example.com", Some(password));

    (app, users, taylor)
}

fn basic(login: &str, password: &str) -> String {
    format!("Basic {}", STANDARD.encode(format!("{login}:{password}")))
}

#[tokio::test]
async fn basic_credentials_log_the_user_in_to_the_session() {
    let (app, _users, taylor) = with_taylor().await;

    let logged_in = app
        .get("/basic")
        .header("authorization", basic("taylor@example.com", "secret-password"))
        .await;
    logged_in
        .assert_ok()
        .assert_see("taylor@example.com")
        .assert_authenticated_as(&taylor);

    // The session has the user now, so the next request needs no credentials...
    app.get("/basic")
        .with_cookies_from(&logged_in)
        .await
        .assert_ok()
        .assert_see("taylor@example.com");
    app.get("/open")
        .with_cookies_from(&logged_in)
        .await
        .assert_see("taylor@example.com");
}

#[tokio::test]
async fn requests_without_matching_basic_credentials_are_asked_for_them() {
    let (app, _users, _taylor) = with_taylor().await;

    let rejected = [
        app.get("/basic").await,
        app.get("/basic")
            .header("authorization", basic("taylor@example.com", "wrong-password"))
            .await,
        app.get("/basic")
            .header("authorization", basic("nobody@example.com", "secret-password"))
            .await,
        app.get("/basic")
            .header("authorization", basic("", "secret-password"))
            .await,
        app.get("/basic").header("authorization", "Bearer token").await,
    ];
    for response in &rejected {
        response
            .assert_status(401)
            .assert_header("www-authenticate", "Basic")
            .assert_error::<InvalidBasicCredentials>()
            .assert_guest();
    }

    app.get("/basic")
        .header("accept", "application/json")
        .await
        .assert_status(401)
        .assert_json_path("message", "Invalid credentials.");
}

#[tokio::test]
async fn a_session_from_before_a_password_change_is_rejected_where_the_check_runs() {
    let (app, users, taylor) = with_taylor().await;
    let change_password = async |password: &str| {
        let hash = app.scope(async || hash::make(password).await).await.unwrap();
        users.update(taylor.id, |user| user.password = Some(hash));
    };

    // Guests and current sessions pass...
    app.get("/checked").await.assert_ok().assert_see("guest");
    let session = app.post("/sessions/taylor@example.com").await;
    app.get("/checked")
        .with_cookies_from(&session)
        .await
        .assert_ok()
        .assert_see("taylor@example.com");

    change_password("changed-elsewhere").await;
    app.get("/checked")
        .with_cookies_from(&session)
        .await
        .assert_status(401)
        .assert_error::<Unauthenticated>()
        .assert_guest();

    // Without the check, the request goes on as a guest's...
    let session = app.post("/sessions/taylor@example.com").await;
    change_password("changed-again").await;
    app.get("/open")
        .with_cookies_from(&session)
        .await
        .assert_ok()
        .assert_see("guest");
}

#[tokio::test]
async fn a_password_change_logs_out_only_where_the_check_runs_when_the_guard_leaves_it_to_the_middleware() {
    let users = Arc::new(Users::default());
    let app = app_with(&users, true);
    let password = app.scope(async || hash::make("secret-password").await).await.unwrap();
    let taylor = users.add("taylor@example.com", Some(password));
    let change_password = async |password: &str| {
        let hash = app.scope(async || hash::make(password).await).await.unwrap();
        users.update(taylor.id, |user| user.password = Some(hash));
    };

    let session = app.post("/sessions/taylor@example.com").await;
    change_password("changed-elsewhere").await;

    // Without the check, the session keeps its user, as PHP Laravel's does...
    app.get("/open")
        .with_cookies_from(&session)
        .await
        .assert_ok()
        .assert_see("taylor@example.com");
    app.get("/open")
        .with_cookies_from(&session)
        .await
        .assert_ok()
        .assert_see("taylor@example.com");

    // The check logs the session out, and it stays logged out...
    let checked = app.get("/checked").with_cookies_from(&session).await;
    checked
        .assert_status(401)
        .assert_error::<Unauthenticated>()
        .assert_guest();
    app.get("/open")
        .with_cookies_from(&checked)
        .await
        .assert_ok()
        .assert_see("guest");

    // A login after the change passes the check...
    let session = app.post("/sessions/taylor@example.com").await;
    app.get("/checked")
        .with_cookies_from(&session)
        .await
        .assert_ok()
        .assert_see("taylor@example.com");
}

#[tokio::test]
async fn a_user_who_was_deleted_is_a_guest_to_the_session_check() {
    let (app, users, _taylor) = with_taylor().await;

    let session = app.post("/sessions/taylor@example.com").await;
    users.0.lock().unwrap().clear();

    app.get("/checked")
        .with_cookies_from(&session)
        .await
        .assert_ok()
        .assert_see("guest");
}

#[tokio::test]
async fn sensitive_routes_ask_for_a_recent_password_confirmation() {
    let (app, _users, _taylor) = with_taylor().await;

    let asked = app.get("/secure").await;
    asked
        .assert_redirect_contains("/confirm")
        .assert_session_where::<String>("url.intended", |url| url.ends_with("/secure"));
    app.post("/secure")
        .await
        .assert_redirect_to("https://accounts.example.com/confirm");
    app.get("/secure")
        .header("accept", "application/json")
        .await
        .assert_status(423)
        .assert_exact_json(json!({ "message": "Password confirmation required." }));
    // Without a page to redirect to, a browser gets the same response...
    app.get("/locked")
        .await
        .assert_status(423)
        .assert_json_path("message", "Password confirmation required.");

    let confirmed = app.post("/confirm").with_cookies_from(&asked).await;
    confirmed.assert_ok();
    app.get("/secure")
        .with_cookies_from(&confirmed)
        .await
        .assert_ok()
        .assert_see("secure");
    app.get("/locked")
        .with_cookies_from(&confirmed)
        .await
        .assert_ok()
        .assert_see("unlocked");
}

#[tokio::test]
async fn password_confirmations_expire() {
    let (app, _users, _taylor) = with_taylor().await;
    let now = laravel::time::Timestamp::now().as_second();
    let confirmed = |seconds_ago: i64| json!({ "auth.password_confirmed_at": now - seconds_ago });

    // Three hours by default...
    app.get("/secure").with_session(confirmed(10_700)).await.assert_ok();
    app.get("/secure")
        .with_session(confirmed(10_900))
        .await
        .assert_redirect_contains("/confirm");

    // ...or as long as the middleware says.
    app.get("/locked").with_session(confirmed(30)).await.assert_ok();
    app.get("/locked").with_session(confirmed(90)).await.assert_status(423);
}

#[tokio::test]
async fn routes_let_through_only_the_users_a_policy_allows() {
    let (app, users, taylor) = with_taylor().await;
    let editor = users.add("editor@example.com", None);

    app.post("/posts")
        .acting_as(&editor)
        .await
        .assert_ok()
        .assert_see("created");
    app.post("/posts")
        .acting_as(&taylor)
        .header("accept", "application/json")
        .await
        .assert_forbidden()
        .assert_json_path("message", "This action is unauthorized.");
    // A guest is denied, not sent to log in...
    app.post("/posts").await.assert_forbidden();

    app.put(format!("/posts/{}", taylor.id))
        .acting_as(&taylor)
        .await
        .assert_ok()
        .assert_see("updated");
    app.put(format!("/posts/{}", editor.id))
        .acting_as(&taylor)
        .header("accept", "application/json")
        .await
        .assert_forbidden()
        .assert_json_path("message", "You do not own this post.");
    app.put(format!("/posts/{}", taylor.id)).await.assert_forbidden();
}

#[tokio::test]
async fn logged_in_users_are_redirected_to_the_given_path() {
    let (app, _users, _taylor) = with_taylor().await;

    app.get("/guests-only").await.assert_ok().assert_see("welcome");

    let session = app.post("/sessions/taylor@example.com").await;
    app.get("/guests-only")
        .with_cookies_from(&session)
        .await
        .assert_redirect_contains("/dashboard");
}

#[tokio::test]
async fn guests_are_answered_as_unverified_users_when_asked() {
    let (app, _users, taylor) = with_taylor().await;

    // A user type that doesn't verify emails counts as verified...
    app.get("/verified")
        .acting_as(&taylor)
        .await
        .assert_ok()
        .assert_see("verified");

    app.get("/verified")
        .await
        .assert_redirect_contains("/verify-email")
        .assert_session_where::<String>("url.intended", |url| url.ends_with("/verified"));
    app.get("/verified")
        .header("accept", "application/json")
        .await
        .assert_forbidden()
        .assert_json_path("message", "Your email address is not verified.");
    // Without a page to send a browser to, it gets the `403` too...
    app.get("/verified-or-403").await.assert_forbidden();
}
