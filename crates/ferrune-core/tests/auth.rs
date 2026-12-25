//! End-to-end tests of what the login screen does besides password logins: single sign-on,
//! registration and password reset.
//!
//! The registration token flow runs against the local homeserver (see `live.rs`):
//!
//! ```sh
//! cargo test -p ferrune-core --test auth -- --ignored
//! ```
//!
//! Tuwunel has no identity provider, email or other registration stages here, so those run
//! against a mock homeserver and need nothing.

// Shared with live.rs, which uses the rest of it.
#[allow(dead_code)]
mod support;

use std::{
    io::{Read, Write},
    net::TcpStream,
    sync::{Arc, LazyLock, Mutex},
    time::{Duration, Instant},
};

use ferrune_core::{
    AccountManager, AccountPage, AuthRequest, AuthUpdate, Brand, BrowserTask, Command, EmailNeed, NewAccount, PROVIDER_ICON,
    RegisterFailure, RegisterField, ResetTicket, ServerInfo, SettingsOp, SettingsRequest, Stage, StageReply, UsernameCheck, Zeroizing,
};
use serde_json::{Value, json};
use support::{Device, HOMESERVER, User};
use wiremock::{
    Mock, MockServer, Request, ResponseTemplate,
    matchers::{method, path, path_regex},
};

const PASSWORD: &str = "correct horse battery";

impl Device {
    /// The engine's next answer to a login screen request.
    fn update(&mut self, what: &str) -> AuthUpdate {
        self.wait(what, |m| (!m.auth.is_empty()).then_some(()));
        self.model.auth.pop_front().expect("just seen")
    }

    fn stage(&mut self, what: &str) -> (Stage, Option<String>) {
        match self.update(what) {
            AuthUpdate::Stage { stage, error } => (stage, error),
            other => panic!("expected {what}, got {other:?}"),
        }
    }

    fn register_failure(&mut self, what: &str) -> RegisterFailure {
        match self.update(what) {
            AuthUpdate::RegisterFailed(failure) => failure,
            other => panic!("expected {what}, got {other:?}"),
        }
    }

    fn reply(&self, reply: StageReply) {
        self.send(Command::Auth(AuthRequest::Stage(reply)));
    }

    fn resolve(&mut self, server: &str) -> Result<ServerInfo, String> {
        self.model.server = None;
        self.send(Command::ResolveServer(server.into()));
        self.wait("server info", |m| m.server.clone())
    }

    /// The page the engine opens next.
    fn opened(&mut self, what: &str) -> url::Url {
        self.wait(what, |m| (!m.opened.is_empty()).then_some(()));
        self.model.opened.remove(0).parse().expect("a URL")
    }

    fn logged_in(&mut self) {
        self.wait("login", |m| {
            assert_eq!(m.login_failed, None);
            m.account.as_ref().map(drop)
        });
    }

    /// The store folders of this device's accounts.
    fn stores(&self) -> usize {
        std::fs::read_dir(self.data_dir().join("stores")).map_or(0, Iterator::count)
    }

    fn assert_no_stores(&self) {
        let deadline = Instant::now() + Duration::from_secs(5);
        while self.stores() > 0 {
            assert!(Instant::now() < deadline, "an abandoned login leaves no store behind");
            std::thread::sleep(Duration::from_millis(20));
        }
    }
}

fn account(server: &str, username: &str, email: Option<&str>) -> NewAccount {
    NewAccount {
        server: server.into(),
        username: username.into(),
        password: Zeroizing::new(PASSWORD.into()),
        email: email.map(Into::into),
    }
}

fn register(server: &str, username: &str, email: Option<&str>) -> Command {
    Command::Auth(AuthRequest::Register(account(server, username, email)))
}

fn token(token: &str) -> StageReply {
    StageReply::Token(Zeroizing::new(token.into()))
}

#[test]
#[ignore = "needs local homeserver"]
fn registers_with_a_token_and_restores() {
    let taken = User::register("taken");
    let taken = taken.id.trim_start_matches('@').split(':').next().unwrap().to_owned();
    let nanos = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).unwrap().as_nanos();
    let username = format!("signup-{nanos:x}");
    let mut device = Device::new("new");

    let info = device.resolve(HOMESERVER).expect("the server is up");
    assert!(info.password && !info.oauth && info.sso.is_none(), "{info:?}");
    let server = info.server;
    device.send(Command::Auth(AuthRequest::LoadRegistration { server: server.clone() }));
    let AuthUpdate::Registration(Ok(EmailNeed::None)) = device.update("open registration") else { panic!("registration is open") };

    // Typing asks about every version of the name; only the last is looked up.
    let mut check = |names: &[&str]| {
        for name in names {
            device.send(Command::Auth(AuthRequest::CheckUsername { server: server.clone(), username: (*name).into() }));
        }
        match device.update("username check") {
            AuthUpdate::Username { username, check } => {
                assert_eq!(username, *names.last().unwrap());
                check
            }
            other => panic!("expected a username check, got {other:?}"),
        }
    };
    assert_eq!(check(&["sig", "signu", &username]), UsernameCheck::Available);
    assert_eq!(check(&[&taken]), UsernameCheck::Taken);
    assert!(matches!(check(&["no spaces"]), UsernameCheck::Invalid(_)));

    device.send(register(&server, &taken, None));
    let failure = device.register_failure("taken username");
    assert_eq!(failure.field, Some(RegisterField::Username), "{failure:?}");
    device.assert_no_stores();

    device.send(register(&server, &username, None));
    assert_eq!(device.stage("token stage"), (Stage::Token, None));
    device.reply(token("wrong"));
    let (stage, error) = device.stage("token refused");
    assert_eq!(stage, Stage::Token);
    assert!(error.is_some_and(|error| error.contains("token")), "says what's wrong");
    // Another lookup meanwhile doesn't disturb the registration.
    device.send(Command::Auth(AuthRequest::CheckUsername { server: server.clone(), username: username.clone() }));
    assert!(matches!(device.update("username check"), AuthUpdate::Username { check: UsernameCheck::Available, .. }));
    device.reply(token(" ferrune-dev\n"));
    device.logged_in();
    assert_eq!(device.user_id(), format!("@{username}:localhost"));
    device.wait("sync running", |m| (m.sync == Some(ferrune_core::SyncStatus::Running)).then_some(()));

    let id = device.device_id();
    device.restart();
    device.send(Command::Restore);
    device.logged_in();
    assert_eq!(device.device_id(), id, "the registered session is the one restored");
}

/// Runs the mock homeserver; the engine has its own runtime.
static RUNTIME: LazyLock<tokio::runtime::Runtime> = LazyLock::new(|| tokio::runtime::Runtime::new().expect("runtime"));

/// A homeserver answering only what a test mounts, besides the versions.
struct Homeserver(MockServer);

impl Homeserver {
    /// `flows` are the login types it offers.
    fn start(flows: Value) -> Self {
        let server = Self(RUNTIME.block_on(MockServer::start()));
        server.reply("GET", "/_matrix/client/versions", 200, json!({ "versions": ["v1.1", "v1.11", "v1.15"] }));
        server.reply("GET", "/_matrix/client/v3/login", 200, json!({ "flows": flows }));
        server
    }

    fn mount(&self, mock: Mock) {
        RUNTIME.block_on(mock.mount(&self.0));
    }

    fn reply(&self, verb: &str, at: &str, status: u16, body: Value) {
        self.mount(Mock::given(method(verb)).and(path(at)).respond_with(ResponseTemplate::new(status).set_body_json(body)));
    }

    /// Answers POST requests with what `respond` makes of their JSON body.
    fn on_post(&self, at: &str, respond: impl Fn(Value) -> (u16, Value) + Send + Sync + 'static) {
        self.mount(Mock::given(method("POST")).and(path(at)).respond_with(move |request: &Request| {
            let (status, body) = respond(request.body_json().expect("a JSON body"));
            ResponseTemplate::new(status).set_body_json(body)
        }));
    }

    /// Leaves accounts to an OAuth provider at the same address.
    fn delegate_auth(&self, prompts: Value) {
        let url = self.url();
        self.reply("GET", "/_matrix/client/v1/auth_metadata", 200, json!({
            "issuer": url,
            "authorization_endpoint": format!("{url}authorize"),
            "token_endpoint": format!("{url}token"),
            "registration_endpoint": format!("{url}clients"),
            "revocation_endpoint": format!("{url}revoke"),
            "account_management_uri": format!("{url}account"),
            "response_types_supported": ["code"],
            "response_modes_supported": ["query", "fragment"],
            "grant_types_supported": ["authorization_code", "refresh_token"],
            "code_challenge_methods_supported": ["S256"],
            "prompt_values_supported": prompts,
        }));
    }

    /// Signs Alice in with her password; she has another session, `PHONE`.
    fn password_session(&self) -> Device {
        self.reply("POST", "/_matrix/client/v3/login", 200, json!({ "user_id": "@alice:example.org", "access_token": "secret", "device_id": "HERE" }));
        self.reply("GET", "/_matrix/client/v3/devices", 200, json!({ "devices": [{ "device_id": "HERE" }, { "device_id": "PHONE" }] }));
        let mut device = Device::new("sessions");
        device.send(Command::LoginPassword { server: self.url(), user: "alice".into(), password: Zeroizing::new(PASSWORD.into()) });
        device.logged_in();
        device
    }

    /// The bodies of the requests to sign sessions out.
    fn deleted_devices(&self) -> Vec<Value> {
        let requests = RUNTIME.block_on(self.0.received_requests()).expect("recorded requests");
        requests.iter().filter(|r| r.url.path().ends_with("/delete_devices")).map(|r| r.body_json().expect("a JSON body")).collect()
    }

    fn url(&self) -> String {
        format!("{}/", self.0.uri())
    }
}

/// Loads `url` as the browser would; whether anything listens there.
fn visit(url: &url::Url) -> bool {
    let address = (url.host_str().expect("host"), url.port().expect("port"));
    let Ok(mut stream) = TcpStream::connect(address) else { return false };
    let target = &url[url::Position::BeforePath..];
    write!(stream, "GET {target} HTTP/1.1\r\nHost: {}\r\nConnection: close\r\n\r\n", address.0).expect("request");
    let mut page = String::new();
    stream.read_to_string(&mut page).expect("page");
    page.contains("return to Ferrune")
}

/// Where the identity provider sends the browser after signing in.
fn sso_callback(login: &url::Url) -> url::Url {
    let (_, redirect) = login.query_pairs().find(|(name, _)| name == "redirectUrl").expect("a redirect");
    let mut redirect: url::Url = redirect.parse().expect("a redirect URL");
    redirect.query_pairs_mut().append_pair("loginToken", "from-the-provider");
    redirect
}

#[test]
fn signs_in_with_an_identity_provider() {
    let server = Homeserver::start(json!([{
        "type": "m.login.sso",
        "identity_providers": [
            { "id": "oidc-github", "name": "GitHub", "brand": "github", "icon": "mxc://example.org/github" },
            { "id": "saml", "name": "Example Corp", "icon": "mxc://example.org/corp" },
        ],
    }, { "type": "m.login.token" }]));
    server.mount(
        Mock::given(method("GET"))
            .and(path_regex("^/_matrix/media/[^/]+/thumbnail/example.org/corp$"))
            .respond_with(ResponseTemplate::new(200).set_body_bytes("an icon")),
    );
    server.on_post("/_matrix/client/v3/login", |body| {
        if body["type"] == "m.login.token" && body["token"] == "from-the-provider" {
            (200, json!({ "user_id": "@alice:example.org", "access_token": "secret", "device_id": "SSO" }))
        } else {
            (403, json!({ "errcode": "M_FORBIDDEN", "error": "Invalid login token" }))
        }
    });
    let mut device = Device::new("sso");

    let info = device.resolve(&server.url()).expect("single sign-on alone is enough");
    assert!(!info.password && !info.oauth);
    let providers = info.sso.expect("single sign-on");
    assert_eq!((&*providers[0].id, &*providers[0].name, providers[0].brand), ("oidc-github", "GitHub", Some(Brand::GitHub)));
    assert_eq!((&*providers[1].name, providers[1].brand), ("Example Corp", None));
    let icon = providers[1].icon.clone().expect("the server's icon");
    let bytes = device.wait("the provider's icon", |m| m.media.get(icon.key()).cloned());
    assert_eq!(bytes.as_deref(), Ok(&b"an icon"[..]), "{PROVIDER_ICON:?}");

    // Cancelling closes the door the browser would come back through.
    let sso = |provider: &str| Command::Auth(AuthRequest::Sso { server: info.server.clone(), provider: Some(provider.into()) });
    device.send(sso("saml"));
    let abandoned = device.opened("the provider's page");
    device.send(Command::CancelLogin);
    assert!(matches!(device.update("confirmation"), AuthUpdate::Cancelled));
    device.assert_no_stores();
    visit(&sso_callback(&abandoned));
    device.settle(Duration::from_millis(200));
    assert!(device.model.account.is_none() && device.model.login_failed.is_none(), "nothing comes of a cancelled login");

    device.send(sso("oidc-github"));
    let page = device.opened("the provider's page");
    assert!(page.path().ends_with("/login/sso/redirect/oidc-github"), "{page}");
    assert!(visit(&sso_callback(&page)), "the browser is told to go back");
    device.logged_in();
    assert_eq!((device.user_id().as_str(), device.device_id().as_str()), ("@alice:example.org", "SSO"));
    assert_eq!(device.secrets.accounts(), ["@alice:example.org"], "the session is saved");
    assert_eq!(device.stores(), 1);
}

#[test]
fn offers_single_sign_on_next_to_passwords() {
    let server = Homeserver::start(json!([{ "type": "m.login.password" }, { "type": "m.login.sso" }]));
    server.reply("POST", "/_matrix/client/v3/login", 403, json!({ "errcode": "M_FORBIDDEN", "error": "Invalid password" }));
    let mut device = Device::new("both");
    let info = device.resolve(&server.url()).expect("a supported server");
    assert!(info.password);
    assert_eq!(info.sso.as_deref(), Some(&[][..]), "the server picks the identity provider");

    device.send(Command::Auth(AuthRequest::Sso { server: info.server.clone(), provider: None }));
    let page = device.opened("the server's page");
    assert!(page.path().ends_with("/login/sso/redirect"), "{page}");
    // A password login replaces the one waiting for the browser.
    device.send(Command::LoginPassword {
        server: info.server.to_string(),
        user: "alice".into(),
        password: Zeroizing::new(PASSWORD.into()),
    });
    let error = device.wait("wrong password", |m| m.login_failed.clone());
    assert!(error.contains("Invalid password"), "{error}");

    let bare = Homeserver::start(json!([{ "type": "org.example.smartcard" }]));
    assert!(device.resolve(&bare.url()).is_err(), "no way to sign in there");
}

/// How far the mock server's one registration is.
#[derive(Default)]
struct SignUp {
    completed: Vec<String>,
    /// The email credentials it made up its mind about.
    client_secret: Option<Value>,
    emails: u64,
    link_opened: bool,
    /// The browser page finished this stage.
    page_done: Option<&'static str>,
}

const STAGES: [&str; 5] = ["m.login.recaptcha", "m.login.terms", "org.example.quiz", "m.login.email.identity", "m.login.dummy"];

impl SignUp {
    fn register(&mut self, body: &Value) -> (u16, Value) {
        if body["username"] == "taken" {
            return (400, json!({ "errcode": "M_USER_IN_USE", "error": "User ID already taken." }));
        }
        let auth = &body["auth"];
        let mut error = None;
        if !auth.is_null() {
            assert_eq!(auth["session"], "session/1");
            let done = match auth["type"].as_str() {
                None => self.page_done.take(),
                Some("m.login.email.identity") => {
                    assert_eq!(auth["threepid_creds"]["sid"], "sid1");
                    assert_eq!(Some(&auth["threepid_creds"]["client_secret"]), self.client_secret.as_ref());
                    self.link_opened.then_some("m.login.email.identity")
                }
                Some(stage) => STAGES.into_iter().find(|known| *known == stage),
            };
            match done {
                Some(stage) => self.completed.push(stage.into()),
                None => error = Some("Not finished"),
            }
        }
        if self.completed == STAGES {
            assert_eq!(body["password"], PASSWORD);
            return (200, json!({ "user_id": "@new:example.org", "access_token": "secret", "device_id": "NEW" }));
        }
        let mut info = json!({
            "session": "session/1",
            "flows": [{ "stages": ["m.login.msisdn", "m.login.dummy"] }, { "stages": STAGES }, { "stages": ["m.login.recaptcha", "m.login.dummy"] }],
            "completed": self.completed,
            "params": {
                "m.login.recaptcha": { "public_key": "key" },
                "m.login.terms": { "policies": { "privacy": { "version": "1", "en": { "name": "Privacy Policy", "url": "https://example.org/privacy" } } } },
            },
        });
        if let Some(error) = error {
            info["errcode"] = "M_UNAUTHORIZED".into();
            info["error"] = error.into();
        }
        (401, info)
    }
}

#[test]
fn registers_through_every_kind_of_stage() {
    let server = Homeserver::start(json!([{ "type": "m.login.password" }]));
    let sign_up = Arc::new(Mutex::new(SignUp::default()));
    let state = sign_up.clone();
    server.on_post("/_matrix/client/v3/register", move |body| state.lock().unwrap().register(&body));
    let state = sign_up.clone();
    server.on_post("/_matrix/client/v3/register/email/requestToken", move |body| {
        if body["email"] == "used@example.org" {
            return (400, json!({ "errcode": "M_THREEPID_IN_USE", "error": "Email is already in use" }));
        }
        let mut state = state.lock().unwrap();
        state.emails += 1;
        assert_eq!(body["send_attempt"], state.emails, "a new attempt sends the email again");
        let secret = state.client_secret.get_or_insert_with(|| body["client_secret"].clone());
        assert_eq!(*secret, body["client_secret"]);
        (200, json!({ "sid": "sid1" }))
    });
    let url: Arc<str> = server.url().into();
    let mut device = Device::new("stages");

    device.send(Command::Auth(AuthRequest::LoadRegistration { server: url.clone() }));
    assert!(matches!(device.update("open registration"), AuthUpdate::Registration(Ok(EmailNeed::Optional))));
    device.send(register(&url, "taken", None));
    assert_eq!(device.register_failure("taken username").field, Some(RegisterField::Username));

    device.send(register(&url, "new", Some("new@example.org")));
    // A captcha takes the browser.
    let (stage, error) = device.stage("captcha");
    let Stage::Browser { task: BrowserTask::Captcha, url: page } = stage.clone() else { panic!("{stage:?}") };
    assert_eq!(error, None);
    assert!(page.ends_with("/_matrix/client/v3/auth/m.login.recaptcha/fallback/web?session=session%2F1"), "{page}");
    assert_eq!(device.opened("captcha page").as_str(), &*page);
    // Too early: it's offered again, without opening another page.
    device.reply(StageReply::Continue);
    let (again, error) = device.stage("unfinished captcha");
    assert_eq!((again, error.as_deref()), (stage, Some("Not finished")));
    assert!(device.model.opened.is_empty());
    sign_up.lock().unwrap().page_done = Some("m.login.recaptcha");
    device.reply(StageReply::Continue);

    let (stage, error) = device.stage("terms");
    let Stage::Terms(policies) = stage else { panic!("{stage:?}") };
    assert_eq!((&*policies[0].name, &*policies[0].url, error), ("Privacy Policy", "https://example.org/privacy", None));
    // Not an answer to this stage.
    device.reply(token("stray"));
    device.reply(StageReply::Continue);
    let (stage, _) = device.stage("terms still open");
    assert!(matches!(stage, Stage::Terms(_)));

    // A stage nobody has heard of has a page of its own, too.
    let (stage, _) = device.stage("custom stage");
    assert!(matches!(&stage, Stage::Browser { task: BrowserTask::Other, url } if url.contains("/auth/org.example.quiz/")), "{stage:?}");
    sign_up.lock().unwrap().page_done = Some("org.example.quiz");
    device.reply(StageReply::Continue);

    let address: Arc<str> = "new@example.org".into();
    assert_eq!(device.stage("email"), (Stage::Email { address: address.clone(), sent: 1 }, None));
    device.reply(StageReply::ResendEmail);
    assert_eq!(device.stage("second email"), (Stage::Email { address: address.clone(), sent: 2 }, None));
    device.reply(StageReply::Continue);
    let (stage, error) = device.stage("unopened link");
    assert_eq!(stage, Stage::Email { address, sent: 2 });
    assert!(error.is_some_and(|error| error.contains("link")));
    sign_up.lock().unwrap().link_opened = true;
    device.reply(StageReply::Continue);

    // The dummy stage needs nobody.
    device.logged_in();
    assert_eq!(device.user_id(), "@new:example.org");
    assert_eq!(sign_up.lock().unwrap().emails, 2, "checking the link sends no email");
}

#[test]
fn says_when_an_account_cannot_be_created() {
    let closed = Homeserver::start(json!([{ "type": "m.login.password" }]));
    closed.reply("POST", "/_matrix/client/v3/register", 403, json!({ "errcode": "M_FORBIDDEN", "error": "Registration is disabled" }));
    let mut device = Device::new("closed");
    device.send(Command::Auth(AuthRequest::LoadRegistration { server: closed.url().into() }));
    match device.update("closed registration") {
        AuthUpdate::Registration(Err(reason)) => assert!(reason.contains("doesn't allow new accounts"), "{reason}"),
        other => panic!("{other:?}"),
    }

    let strict = Homeserver::start(json!([{ "type": "m.login.password" }]));
    strict.on_post("/_matrix/client/v3/register", |body| {
        if body["password"].as_str().is_some_and(|password| password.len() > 8) && body["username"] == "weak" {
            return (400, json!({ "errcode": "M_WEAK_PASSWORD", "error": "M_WEAK_PASSWORD: Needs a digit" }));
        }
        (401, json!({ "session": "s", "flows": [{ "stages": ["m.login.email.identity"] }] }))
    });
    strict.reply(
        "POST",
        "/_matrix/client/v3/register/email/requestToken",
        400,
        json!({ "errcode": "M_THREEPID_IN_USE", "error": "Email is already in use" }),
    );
    let url = strict.url();
    device.send(Command::Auth(AuthRequest::LoadRegistration { server: url.as_str().into() }));
    assert!(matches!(device.update("email required"), AuthUpdate::Registration(Ok(EmailNeed::Required))));
    device.send(register(&url, "weak", None));
    let failure = device.register_failure("weak password");
    assert_eq!((failure.field, failure.message.as_str()), (Some(RegisterField::Password), "Needs a digit"));
    device.send(register(&url, "new", None));
    assert_eq!(device.register_failure("no email address").field, Some(RegisterField::Email));
    device.send(register(&url, "new", Some("used@example.org")));
    let failure = device.register_failure("used email address");
    assert_eq!(failure.field, Some(RegisterField::Email));
    assert!(failure.message.contains("already belongs to an account"), "{failure:?}");
    device.assert_no_stores();
}

#[test]
fn resets_a_password_by_email() {
    let server = Homeserver::start(json!([{ "type": "m.login.password" }]));
    let secret = Arc::new(Mutex::new(None));
    let link_opened = Arc::new(Mutex::new(false));
    let sent = secret.clone();
    server.on_post("/_matrix/client/v3/account/password/email/requestToken", move |body| match body["email"].as_str() {
        Some("alice@example.org") => {
            let mut sent = sent.lock().unwrap();
            let (secret, attempts) = sent.get_or_insert_with(|| (body["client_secret"].clone(), 0));
            *attempts += 1;
            assert_eq!((&body["client_secret"], &body["send_attempt"]), (&*secret, &json!(*attempts)));
            (200, json!({ "sid": "reset1" }))
        }
        Some("nobody@example.org") => (400, json!({ "errcode": "M_THREEPID_NOT_FOUND", "error": "Email not found" })),
        _ => (403, json!({ "errcode": "M_THREEPID_DENIED", "error": "Email is not configured" })),
    });
    let opened = link_opened.clone();
    server.on_post("/_matrix/client/v3/account/password", move |body| {
        let auth = &body["auth"];
        assert_eq!((&auth["type"], &auth["threepid_creds"]["sid"]), (&json!("m.login.email.identity"), &json!("reset1")));
        assert_eq!(Some(&auth["threepid_creds"]["client_secret"]), secret.lock().unwrap().as_ref().map(|(secret, _)| secret));
        assert_eq!((&body["new_password"], &body["logout_devices"]), (&json!(PASSWORD), &json!(false)));
        if *opened.lock().unwrap() {
            return (200, json!({}));
        }
        let flows = json!([{ "stages": ["m.login.email.identity"] }]);
        (401, json!({ "session": "s", "flows": flows, "errcode": "M_UNAUTHORIZED", "error": "Unable to get validated threepid" }))
    });
    let url: Arc<str> = server.url().into();
    let mut device = Device::new("reset");
    fn request(device: &mut Device, server: &Arc<str>, email: &str, resend: Option<ResetTicket>) -> Result<ResetTicket, String> {
        device.send(Command::Auth(AuthRequest::RequestPasswordReset { server: server.clone(), email: email.into(), resend }));
        match device.update("reset email") {
            AuthUpdate::ResetEmail(result) => result,
            other => panic!("{other:?}"),
        }
    }

    let error = request(&mut device, &url, "nobody@example.org", None).expect_err("no such account");
    assert!(error.contains("No account"), "{error}");
    let error = request(&mut device, &url, "x@elsewhere.org", None).expect_err("not supported");
    assert!(error.contains("can't reset") && error.contains("Email is not configured"), "{error}");
    let bare = Homeserver::start(json!([{ "type": "m.login.password" }]));
    bare.mount(
        Mock::given(method("POST")).respond_with(
            ResponseTemplate::new(404).set_body_json(json!({ "errcode": "M_UNRECOGNIZED", "error": "Unrecognized request" })),
        ),
    );
    let error = request(&mut device, &bare.url().into(), "alice@example.org", None).expect_err("not supported");
    assert!(error.contains("can't reset passwords by email"), "{error}");

    let ticket = request(&mut device, &url, "alice@example.org", None).expect("sent");
    let ticket = request(&mut device, &url, "alice@example.org", Some(ticket)).expect("sent again");
    assert_eq!(ticket.sent(), 2);
    let mut reset = || {
        let password = Zeroizing::new(PASSWORD.into());
        device.send(Command::Auth(AuthRequest::ResetPassword { ticket: ticket.clone(), password, sign_out_devices: false }));
        match device.update("password reset") {
            AuthUpdate::PasswordReset(result) => result,
            other => panic!("{other:?}"),
        }
    };
    assert!(reset().expect_err("the link isn't open yet").contains("open the link"));
    *link_opened.lock().unwrap() = true;
    assert_eq!(reset(), Ok(()));
}

#[test]
fn oauth_servers_create_and_recover_accounts_on_their_own_pages() {
    let start = |prompts: Value| {
        let server = Homeserver::start(json!([]));
        server.delegate_auth(prompts);
        server.reply("POST", "/clients", 200, json!({ "client_id": "ferrune" }));
        server
    };
    let mut device = Device::new("oauth");
    let server = start(json!(["create"]));
    let info = device.resolve(&server.url()).expect("an OAuth server");
    assert!(info.oauth && !info.password);
    device.send(Command::Auth(AuthRequest::RegisterOAuth { server: info.server.clone() }));
    let page = device.opened("the registration page");
    assert_eq!(page.path(), "/authorize");
    assert!(page.query_pairs().any(|(name, value)| name == "prompt" && value == "create"), "{page}");
    device.send(Command::CancelLogin);
    assert!(matches!(device.update("confirmation"), AuthUpdate::Cancelled));

    device.send(Command::Auth(AuthRequest::RecoveryPage { server: info.server.clone() }));
    match device.update("the recovery page") {
        AuthUpdate::RecoveryPage(page) => assert_eq!(page, Ok(format!("{}account", server.url()))),
        other => panic!("{other:?}"),
    }

    let server = start(json!([]));
    device.send(Command::Auth(AuthRequest::RegisterOAuth { server: server.url().into() }));
    let error = device.wait("no registration there", |m| m.login_failed.clone());
    assert!(error.contains("create accounts"), "{error}");
}

#[test]
fn sessions_of_delegating_servers_are_signed_out_on_the_account_page() {
    let server = Homeserver::start(json!([{ "type": "m.login.password" }]));
    server.delegate_auth(json!([]));
    let mut device = server.password_session();
    device.send(Command::Settings(SettingsRequest::Load));
    let info = device.wait("account details", |m| m.account_info.clone());
    assert_eq!((info.manager, info.can_change_password), (AccountManager::Provider { page: true }, false));

    device.send(Command::Settings(SettingsRequest::AccountPage(AccountPage::SignOut("PHONE".into()))));
    let page = device.opened("the account page");
    assert_eq!(page.as_str(), format!("{}account?action=org.matrix.device_delete&device_id=PHONE", server.url()));
    assert_eq!(server.deleted_devices(), [] as [Value; 0]);
}

#[test]
fn sessions_of_other_servers_are_signed_out_with_the_password() {
    let server = Homeserver::start(json!([{ "type": "m.login.password" }]));
    server.reply(
        "GET",
        "/_matrix/client/v1/auth_metadata",
        404,
        json!({ "errcode": "M_UNRECOGNIZED", "error": "Unrecognized request" }),
    );
    server.on_post("/_matrix/client/v3/delete_devices", |body| {
        if body["auth"]["type"] == "m.login.password" && body["auth"]["password"] == PASSWORD {
            return (200, json!({}));
        }
        (401, json!({ "session": "s", "flows": [{ "stages": ["m.login.password"] }], "params": {} }))
    });
    let mut device = server.password_session();
    device.send(Command::Settings(SettingsRequest::Load));
    let info = device.wait("account details", |m| m.account_info.clone());
    assert_eq!(info.manager, AccountManager::Homeserver);

    device.send(Command::Settings(SettingsRequest::SignOutDevices {
        devices: Box::new(["PHONE".into()]),
        password: Some(Zeroizing::new(PASSWORD.into())),
    }));
    let done = device.wait("signed out", |m| m.settings_done.first().cloned());
    assert_eq!(done, (SettingsOp::SignOut, Ok(())));
    assert!(server.deleted_devices().iter().all(|body| body["devices"] == json!(["PHONE"])));
    assert!(device.model.opened.is_empty(), "nothing needs the browser");
}

#[test]
fn an_unreachable_or_failing_server_does_not_say_who_manages_the_account() {
    let metadata = || Mock::given(method("GET")).and(path("/_matrix/client/v1/auth_metadata"));
    let unreachable = metadata().respond_with_err(|_: &Request| std::io::Error::from(std::io::ErrorKind::ConnectionReset));
    let failing = metadata().respond_with(ResponseTemplate::new(502));
    for answer in [unreachable, failing] {
        let server = Homeserver::start(json!([{ "type": "m.login.password" }]));
        server.mount(answer);
        let mut device = server.password_session();
        device.send(Command::Settings(SettingsRequest::Load));
        let info = device.wait("account details", |m| m.account_info.clone());
        assert_eq!((info.manager, info.can_change_password), (AccountManager::Unknown, false));
    }
}

#[test]
fn passwords_stay_out_of_debug_output() {
    let command = register("https://example.org/", "alice", None);
    let reset = AuthRequest::ResetPassword {
        ticket: ResetTicket::preview(),
        password: Zeroizing::new(PASSWORD.into()),
        sign_out_devices: true,
    };
    for shown in [format!("{command:?}"), format!("{reset:?}"), format!("{:?}", token("s3cret"))] {
        assert!(!shown.contains(PASSWORD) && !shown.contains("s3cret"), "{shown}");
    }
}
