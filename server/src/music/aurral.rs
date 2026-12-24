//! Aurral's own calls for the people who use it (3.5.2, `/api/auth` and `/api/users`), as the
//! server makes them for an admin. What Aurral says in words stays here: only fixed problem
//! codes leave this module.
//!
//! **What shapes it:**
//! - A name and a password are taken two ways. *Signed in* (`/api/auth/login`), which gives a
//!   token, and which Aurral asks for within the last 15 minutes before it changes another
//!   person's password. Or *sent with the question* (HTTP Basic), which leaves nothing behind.
//! - Ten refused sign-ins in 15 minutes shut that address out of signing in, and this server is
//!   one address for everybody. So only the admin's own login is ever tried there.
//! - There is no call for one user: the list is read, and the user found in it by number.
//! - Every user name is kept in small letters, whatever was typed.

use std::time::{Duration, Instant};

use axum::http::Method;
use base64::Engine;
use nexus_core::nexus::{account::MusicSalt, admin::MusicProblem::{self, *}, music::SaltedToken};
use serde::Deserialize;
use serde_json::{Value, json};
use zeroize::Zeroizing;

use super::MusicClient;

/// How long a sign-in is used: less than the 15 minutes Aurral counts it as recent for.
const SIGNED_IN_FOR: Duration = Duration::from_secs(10 * 60);

#[derive(Deserialize)]
struct User {
    id: u64,
    username: String,
    role: String,
    #[serde(default)]
    status: Option<String>,
}

impl User {
    fn admin(&self) -> bool { self.role == "admin" }
    fn active(&self) -> bool { self.status.as_deref().is_none_or(|status| status == "active") }
}

/// An admin's sign-in.
#[derive(Clone)]
pub struct Login {
    pub id: String,
    token: Zeroizing<String>,
}

/// Who a question is asked as.
#[derive(Clone, Copy)]
pub enum As<'a> {
    SignedIn(&'a Login),
    Person { name: &'a str, password: &'a str },
}

impl As<'_> {
    /// The `Authorization` header, whole.
    pub fn header(&self) -> Zeroizing<String> {
        match self {
            Self::SignedIn(login) => Zeroizing::new(format!("Bearer {}", login.token.as_str())),
            Self::Person { name, password } => {
                let pair = Zeroizing::new(format!("{name}:{password}"));
                let coded = Zeroizing::new(base64::engine::general_purpose::STANDARD.encode(pair.as_bytes()));
                Zeroizing::new(format!("Basic {}", coded.as_str()))
            }
        }
    }
}

/// A user's number, as Aurral gives it.
pub fn valid_id(id: &str) -> bool {
    id.parse::<u64>().is_ok_and(|n| n > 0 && n <= i64::MAX as u64 && n.to_string() == id)
}

pub fn valid_username(name: &str) -> bool {
    // Kept to what needs no spelling out in a form or a header, and has no `:` in it, which
    // would end the name early in one.
    !name.is_empty() && name.len() <= 64 && name.bytes()
        .all(|c| c.is_ascii_alphanumeric() || b"._+-".contains(&c))
}

pub struct Native<'a> {
    pub client: &'a MusicClient,
    pub address: &'a str,
}

#[derive(Default)]
pub struct SessionCache {
    pub signed_in: Option<(u64, Instant, Login)>,
    retry_at: Option<Instant>,
    /// The saved sign-in that was refused, and when.
    refused: Option<(u64, Instant)>,
}

/// Ten wrong sign-ins in 15 minutes and Aurral takes none from this server, for anybody.
const REFUSED_FOR: Duration = Duration::from_secs(3 * 60);

impl SessionCache {
    pub async fn login(&mut self, api: &Native<'_>, name: &str, password: &str) -> Result<Login, MusicProblem> {
        if self.retry_at.is_some_and(|until| Instant::now() < until) {
            return Err(Busy);
        }
        let result = api.login(name, password).await;
        if matches!(result, Err(Busy)) {
            self.retry_at = Some(Instant::now() + Duration::from_secs(60));
        }
        result
    }

    pub fn ended(&mut self, login: &Login) {
        self.signed_in.take_if(|(_, _, known)| known.token == login.token);
    }

    pub async fn admin(
        &mut self, api: &Native<'_>, revision: u64, name: &str, password: &str,
    ) -> Result<&Login, MusicProblem> {
        if !self.signed_in.as_ref().is_some_and(|(saved, at, _)| *saved == revision && at.elapsed() < SIGNED_IN_FOR) {
            // The last sign-in's token would live 30 days in Aurral.
            if let Some((_, _, old)) = self.signed_in.take() { api.sign_out(&old).await; }
            if self.refused.is_some_and(|(saved, at)| saved == revision && at.elapsed() < REFUSED_FOR) { return Err(LoginRefused); }
            let login = self.login(api, name, password).await;
            self.refused = matches!(login, Err(LoginRefused)).then(|| (revision, Instant::now()));
            let login = login?;
            if let Err(reason) = api.check_admin(&login).await { api.sign_out(&login).await; return Err(reason); }
            self.signed_in = Some((revision, Instant::now(), login));
        }
        Ok(&self.signed_in.as_ref().expect("a checked login").2)
    }
}

impl Native<'_> {
    pub async fn login(&self, name: &str, password: &str) -> Result<Login, MusicProblem> {
        #[derive(serde::Serialize)]
        struct Credentials<'a> { username: &'a str, password: &'a str }
        #[derive(Deserialize)]
        struct SignedIn { token: String, user: User }
        let body = Zeroizing::new(serde_json::to_vec(&Credentials { username: name, password }).map_err(|_| Incompatible)?);
        let (status, body) = self.client.native(self.address, "/api/auth/login", Method::POST, None, &body).await
            .ok_or(Unreachable)?;
        let body = Zeroizing::new(body);
        match status {
            // 403: the user is switched off in Aurral, or signing in with a password is.
            401 | 403 => return Err(LoginRefused),
            429 => return Err(Busy),
            502..=504 => return Err(Unreachable),
            200 => {}
            _ => return Err(Incompatible),
        }
        let SignedIn { token, user } = serde_json::from_slice(&body).map_err(|_| Incompatible)?;
        let token = Zeroizing::new(token);
        if user.id == 0 || !user.username.eq_ignore_ascii_case(name)
            || !(16..=8192).contains(&token.len()) || !token.bytes().all(|c| c.is_ascii_graphic()) {
            return Err(Incompatible);
        }
        if !user.admin() { return Err(AdminRequired); }
        Ok(Login { id: user.id.to_string(), token })
    }

    /// Best effort: a token left behind runs out by itself.
    pub async fn sign_out(&self, login: &Login) {
        let _ = self.request(As::SignedIn(login), "/api/auth/logout", Method::POST, b"{}").await;
    }

    async fn request(
        &self, who: As<'_>, path: &str, method: Method, body: &[u8],
    ) -> Result<(u16, Vec<u8>), MusicProblem> {
        match self.client.native(self.address, path, method, Some(&who.header()), body).await {
            None => Err(Unreachable),
            Some((401 | 403, _)) => Err(LoginRefused),
            Some((429, _)) => Err(Busy),
            Some((502..=504, _)) => Err(Unreachable),
            Some(answer) => Ok(answer),
        }
    }

    async fn users(&self, login: &Login) -> Result<Vec<User>, MusicProblem> {
        let (status, body) = self.request(As::SignedIn(login), "/api/users", Method::GET, &[]).await?;
        if status != 200 { return Err(Incompatible); }
        serde_json::from_slice(&body).map_err(|_| Incompatible)
    }

    pub async fn check_admin(&self, login: &Login) -> Result<(), MusicProblem> {
        match self.users(login).await?.iter().find(|user| user.id.to_string() == login.id) {
            Some(user) if user.admin() && user.active() => Ok(()),
            _ => Err(Incompatible),
        }
    }

    /// Makes a user who may listen, keep playlists and ask for music, and nothing else,
    /// whatever Aurral gives a new user by itself.
    pub async fn create(&self, login: &Login, username: &str, password: &str) -> Result<String, MusicProblem> {
        #[derive(serde::Serialize)]
        struct NewUser<'a> { username: &'a str, password: &'a str, role: &'static str, permissions: Value }
        let body = Zeroizing::new(serde_json::to_vec(&NewUser {
            username, password, role: "user", permissions: permissions(),
        }).map_err(|_| Incompatible)?);
        let (status, body) = self.request(As::SignedIn(login), "/api/users", Method::POST, &body).await?;
        match status {
            201 => {
                let made: User = serde_json::from_slice(&body).map_err(|_| Uncertain)?;
                if made.id == 0 || made.admin() || !made.username.eq_ignore_ascii_case(username) { return Err(Uncertain); }
                Ok(made.id.to_string())
            }
            409 => Err(NameTaken),
            400 | 404 | 405 | 422 => Err(Rejected),
            _ => Err(Uncertain),
        }
    }

    /// Whose a name and password are, if they are anybody's: how a user this server made is
    /// known again after an answer was lost.
    pub async fn whose(&self, username: &str, password: &str) -> Result<Option<String>, MusicProblem> {
        #[derive(Deserialize)]
        struct Me { user: User }
        match self.request(As::Person { name: username, password }, "/api/auth/me", Method::GET, &[]).await {
            Err(LoginRefused) => Ok(None),
            Err(reason) => Err(reason),
            Ok((200, body)) => {
                let Me { user } = serde_json::from_slice(&body).map_err(|_| Incompatible)?;
                // An open Aurral answers as its one admin whoever is asked about.
                if !user.username.eq_ignore_ascii_case(username) || user.admin() || user.id == 0 { return Ok(None); }
                Ok(Some(user.id.to_string()))
            }
            Ok(_) => Err(Incompatible),
        }
    }

    async fn managed(&self, login: &Login, id: &str, name: &str) -> Result<Option<User>, MusicProblem> {
        if id == login.id || !valid_id(id) { return Err(UserChanged); }
        match self.users(login).await?.into_iter().find(|user| user.id.to_string() == id) {
            Some(user) if user.username.eq_ignore_ascii_case(name) && !user.admin() => Ok(Some(user)),
            None => Ok(None),
            _ => Err(UserChanged),
        }
    }

    /// Check that the password installed through Aurral's own API actually works
    /// through the Subsonic API the apps use.
    pub async fn verify_password(&self, username: &str, password: &str) -> Result<(), MusicProblem> {
        let mut salt = [0u8; 32];
        getrandom::fill(&mut salt).map_err(|_| SaveFailed)?;
        let pair = SaltedToken::from_password(password.as_bytes(), MusicSalt::from_random(salt));
        let token = pair.token().expose_hex();
        let form = Zeroizing::new(url::form_urlencoded::Serializer::new(String::new()).extend_pairs([
            ("u", username), ("username", username), ("s", pair.salt().as_str()), ("t", token.as_str()),
            ("v", "1.16.1"), ("c", "nexus-music"), ("f", "json"),
        ]).finish());
        let client = self.client.clone().within(Duration::from_secs(2));
        let (status, body) = client.ask_at(self.address, "/rest/getUser", &form).await.ok_or(Unreachable)?;
        let response: Value = serde_json::from_slice(&body).map_err(|_| Uncertain)?;
        let response = &response["subsonic-response"];
        if status == 200 && response["status"] == "ok"
            && response["user"]["username"].as_str().is_some_and(|name| name.eq_ignore_ascii_case(username)) {
            return Ok(());
        }
        Err(Uncertain)
    }

    pub async fn confirm_created(&self, login: &Login, id: &str, name: &str) -> Result<(), MusicProblem> {
        self.managed(login, id, name).await?.map(|_| ()).ok_or(UserChanged)
    }

    /// A new password for a user of ours. Aurral drops its keeping of the old one with it.
    pub async fn renew(&self, login: &Login, id: &str, name: &str, password: &str) -> Result<(), MusicProblem> {
        #[derive(serde::Serialize)]
        struct NewPassword<'a> { password: &'a str }
        self.managed(login, id, name).await?.ok_or(UserChanged)?;
        let body = Zeroizing::new(serde_json::to_vec(&NewPassword { password }).map_err(|_| Incompatible)?);
        let (status, reply) = self.request(As::SignedIn(login), &format!("/api/users/{id}"), Method::PATCH, &body).await?;
        match status {
            200 => {}
            404 if not_found(&reply) => return Err(UserChanged),
            400 | 405 | 422 => return Err(Rejected),
            _ => return Err(Uncertain),
        }
        // Aurral says `null` with a 200 where it could not write the change down.
        let after: User = serde_json::from_slice(&reply).map_err(|_| Uncertain)?;
        if after.id.to_string() != id || !after.username.eq_ignore_ascii_case(name) || after.admin() { return Err(Uncertain); }
        Ok(())
    }

    pub async fn remove(&self, login: &Login, id: &str, name: &str) -> Result<(), MusicProblem> {
        if self.managed(login, id, name).await?.is_none() { return Ok(()); }
        let (status, body) = self.request(As::SignedIn(login), &format!("/api/users/{id}"), Method::DELETE, &[]).await?;
        match status {
            200 if matches!(serde_json::from_slice::<Value>(&body), Ok(said) if said["success"] == true) => Ok(()),
            404 if not_found(&body) => Ok(()),
            400 | 405 | 422 => Err(Rejected),
            _ => Err(Uncertain),
        }
    }
}

/// Every permission Aurral has, said outright: `addArtist` and `addAlbum` together are its
/// "Download music", which its requests ask for.
fn permissions() -> Value {
    json!({
        "accessPlaylists": true, "accessFlows": true, "addArtist": true, "addAlbum": true,
        "changeMonitoring": false, "editArtistMetadata": false, "editAlbumMetadata": false, "shareFiles": false,
        "deleteArtist": false, "deleteAlbum": false, "deleteTrack": false,
    })
}

/// Aurral's own words for a user who is not there. A proxy's 404 proves nothing.
fn not_found(body: &[u8]) -> bool {
    serde_json::from_slice::<Value>(body).is_ok_and(|said| said["error"] == "User not found")
}
