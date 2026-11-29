//! The native user API used by Navidrome's own web page (0.64.2).
//! Upstream response text stays here. Only fixed problem codes leave this module.

use std::time::{Duration, Instant};

use axum::http::Method;
use nexus_core::nexus::{
    account::MusicSalt, admin::NavidromeProblem::{self, *}, music::SaltedToken,
};
use serde::Deserialize;
use serde_json::{Value, json};
use zeroize::Zeroizing;

use super::MusicClient;

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct LoginBody {
    id: String,
    username: String,
    is_admin: bool,
    token: String,
}

#[derive(Clone)]
pub struct Login {
    pub id: String,
    pub username: String,
    token: Zeroizing<String>,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct UserFields {
    id: String,
    user_name: String,
    is_admin: bool,
    name: String,
    email: String,
    scrobble_filter: String,
    libraries: Vec<Value>,
}

pub struct User {
    fields: UserFields,
    body: Value,
}

pub fn valid_id(id: &str) -> bool {
    !id.is_empty() && id.len() <= 64 && id.bytes().all(|c| c.is_ascii_alphanumeric() || c == b'-')
}

pub fn valid_username(name: &str) -> bool {
    // Keep names usable through both the native and Subsonic APIs. Navidrome's
    // native form requires a nonempty name and checks uniqueness without case.
    !name.is_empty() && name.len() <= 64 && name.bytes()
        .all(|c| c.is_ascii_alphanumeric() || b"._+-".contains(&c))
}

pub fn duplicate(body: &[u8]) -> bool {
    serde_json::from_slice::<Value>(body).ok().is_some_and(|v|
        v["errors"]["userName"].as_str() == Some("ra.validation.unique"))
}

pub struct Native<'a> {
    pub client: &'a MusicClient,
    pub address: &'a str,
}

#[derive(Default)]
pub struct SessionCache {
    pub signed_in: Option<(u64, Instant, Login)>,
    retry_at: Option<Instant>,
}

impl SessionCache {
    pub async fn login(
        &mut self, api: &Native<'_>, name: &str, password: &str,
    ) -> Result<Login, NavidromeProblem> {
        if self.retry_at.is_some_and(|until| Instant::now() < until) {
            return Err(Busy);
        }
        let result = api.login(name, password, true).await;
        if matches!(result, Err(Busy)) {
            self.retry_at = Some(Instant::now() + Duration::from_secs(21));
        }
        result
    }

    pub async fn admin(
        &mut self, api: &Native<'_>, revision: u64, name: &str, password: &str,
    ) -> Result<&Login, NavidromeProblem> {
        if !self.signed_in.as_ref().is_some_and(|(saved, at, _)| *saved == revision && at.elapsed() < Duration::from_secs(3600)) {
            let login = self.login(api, name, password).await?;
            api.check_admin(&login).await?;
            self.signed_in = Some((revision, Instant::now(), login));
        }
        Ok(&self.signed_in.as_ref().expect("a checked login").2)
    }
}

impl Native<'_> {
    pub async fn login(&self, name: &str, password: &str, admin: bool) -> Result<Login, NavidromeProblem> {
        #[derive(serde::Serialize)]
        struct Credentials<'a> { username: &'a str, password: &'a str }
        let body = Zeroizing::new(serde_json::to_vec(&Credentials { username: name, password }).map_err(|_| Incompatible)?);
        let (status, body) = self.client.native(self.address, "/auth/login", Method::POST, None, &body).await
            .ok_or(Unreachable)?;
        let body = Zeroizing::new(body);
        match status {
            401 => return Err(LoginRefused),
            429 => return Err(Busy),
            502 | 503 | 504 => return Err(Unreachable),
            200 => {}
            _ => return Err(Incompatible),
        }
        let row: LoginBody = serde_json::from_slice(&body).map_err(|_| Incompatible)?;
        let token = Zeroizing::new(row.token);
        if !valid_id(&row.id) || row.username != name || token.len() > 8192
            || token.split('.').count() != 3 || token.split('.').any(str::is_empty) || !token.bytes().all(|c| c.is_ascii_alphanumeric() || b".-_".contains(&c)) {
            return Err(Incompatible);
        }
        if row.is_admin != admin {
            return Err(if admin { AdminRequired } else { UserChanged });
        }
        Ok(Login { id: row.id, username: row.username, token })
    }

    async fn request(
        &self, login: &Login, path: &str, method: Method, body: &[u8],
    ) -> Result<(u16, Vec<u8>), NavidromeProblem> {
        match self.client.native(self.address, path, method, Some(&login.token), body).await {
            None => Err(Unreachable),
            Some((401 | 403, _)) => Err(LoginRefused),
            Some((429, _)) => Err(Busy),
            Some((502 | 503 | 504, _)) => Err(Unreachable),
            Some(answer) => Ok(answer),
        }
    }

    pub async fn check_admin(&self, login: &Login) -> Result<(), NavidromeProblem> {
        let (status, body) = self.request(login, "/api/user?_start=0&_end=1", Method::GET, &[]).await?;
        if status != 200 {
            return Err(Incompatible);
        }
        let users: Vec<UserFields> = serde_json::from_slice(&body).map_err(|_| Incompatible)?;
        if users.is_empty() || !users.iter().all(|user| valid_id(&user.id)) {
            return Err(Incompatible);
        }
        match self.user(login, &login.id).await? {
            Some(user) if user.fields.user_name == login.username && user.fields.is_admin => Ok(()),
            _ => Err(Incompatible),
        }
    }

    pub async fn create(
        &self, login: &Login, username: &str, name: &str, email: &str, password: &str,
    ) -> Result<String, NavidromeProblem> {
        #[derive(serde::Serialize)]
        #[serde(rename_all = "camelCase")]
        struct NewUser<'a> { user_name: &'a str, name: &'a str, email: &'a str, is_admin: bool, password: &'a str }
        let body = Zeroizing::new(serde_json::to_vec(&NewUser {
            user_name: username, name, email, is_admin: false, password,
        }).map_err(|_| Incompatible)?);
        let (status, body) = self.request(login, "/api/user", Method::POST, &body).await?;
        match status {
            400 if duplicate(&body) => Err(NameTaken),
            400 | 405 | 422 | 501 => Err(Rejected),
            200 => {
                let value: Value = serde_json::from_slice(&body).map_err(|_| Uncertain)?;
                value["id"].as_str().filter(|id| valid_id(id)).map(str::to_owned).ok_or(Uncertain)
            }
            _ => Err(Uncertain),
        }
    }

    async fn user(&self, login: &Login, id: &str) -> Result<Option<User>, NavidromeProblem> {
        if !valid_id(id) { return Err(UserChanged); }
        let (status, body) = self.request(login, &format!("/api/user/{id}"), Method::GET, &[]).await?;
        match status {
            404 if native_not_found(&body, id) => Ok(None),
            200 => read_user(&body, id).map(Some),
            _ => Err(Incompatible),
        }
    }

    async fn managed(&self, login: &Login, id: &str, name: &str) -> Result<Option<User>, NavidromeProblem> {
        if id == login.id { return Err(UserChanged); }
        match self.user(login, id).await? {
            Some(user) if user.fields.user_name == name && !user.fields.is_admin => Ok(Some(user)),
            None => Ok(None),
            _ => Err(UserChanged),
        }
    }

    /// Check that the password installed through the native API actually works
    /// through the Subsonic API the apps use.
    pub async fn verify_password(&self, username: &str, password: &str) -> Result<(), NavidromeProblem> {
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
            && response["user"]["username"].as_str() == Some(username) {
            return Ok(());
        }
        Err(Uncertain)
    }

    pub async fn confirm_created(&self, login: &Login, id: &str, name: &str) -> Result<(), NavidromeProblem> {
        self.managed(login, id, name).await?.map(|_| ()).ok_or(UserChanged)
    }

    pub async fn renew(&self, login: &Login, id: &str, name: &str, password: &str) -> Result<(), NavidromeProblem> {
        let mut user = self.managed(login, id, name).await?.ok_or(UserChanged)?;
        // Keep the current complete record, including fields added by Navidrome.
        user.body["password"] = json!(password);
        let body = Zeroizing::new(serde_json::to_vec(&user.body).map_err(|_| Incompatible)?);
        if let Some(Value::String(value)) = user.body.as_object_mut().and_then(|row| row.remove("password")) {
            drop(Zeroizing::new(value));
        }
        let (status, reply) = self.request(login, &format!("/api/user/{id}"), Method::PUT, &body).await?;
        match status {
            200 => {}
            404 if native_not_found(&reply, id) => return Err(UserChanged),
            400 | 405 | 422 | 501 => return Err(Rejected),
            _ => return Err(Uncertain),
        }
        let after = read_user(&reply, id).map_err(|_| Uncertain)?;
        let before = user.fields;
        let after = after.fields;
        if after.user_name != name || after.is_admin || before.name != after.name
            || before.email != after.email || before.scrobble_filter != after.scrobble_filter {
            return Err(Uncertain);
        }
        Ok(())
    }

    pub async fn remove(&self, login: &Login, id: &str, name: &str) -> Result<(), NavidromeProblem> {
        if self.managed(login, id, name).await?.is_none() { return Ok(()); }
        let (status, body) = self.request(login, &format!("/api/user/{id}"), Method::DELETE, &[]).await?;
        match status {
            200 if matches!(serde_json::from_slice::<Value>(&body), Ok(Value::Object(fields)) if fields.is_empty()) => Ok(()),
            404 if native_not_found(&body, id) => Ok(()),
            400 | 405 | 422 | 501 => Err(Rejected),
            _ => Err(Uncertain),
        }
    }
}

fn native_not_found(body: &[u8], id: &str) -> bool {
    // Navidrome 0.64.2's native API names the exact resource in a JSON error.
    // A reverse proxy's 404 (including a generic JSON error) proves nothing.
    serde_json::from_slice::<Value>(body).ok()
        .is_some_and(|value| value == json!({"error": format!("user(id:{id}) not found")}))
}

fn read_user(body: &[u8], id: &str) -> Result<User, NavidromeProblem> {
    let fields: UserFields = serde_json::from_slice(body).map_err(|_| Incompatible)?;
    let body: Value = serde_json::from_slice(body).map_err(|_| Incompatible)?;
    if fields.id != id || body.get("password").is_some() || body.get("token").is_some()
        || !fields.libraries.iter().all(|lib| lib["id"].is_i64()) {
        return Err(Incompatible);
    }
    Ok(User { fields, body })
}
