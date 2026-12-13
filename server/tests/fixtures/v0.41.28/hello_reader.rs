use std::fmt;
use std::io::Read;

/// Everything of the backend's is under this, at the root of the music server's origin.
/// With the slash: without it a proxy's rule also catches `/nexusx`.
pub const ROOT: &str = "/nexus/";
/// The backend's calls are under this.
pub const API: &str = "/nexus/api/";
/// `GET`: what the backend is and what it does. Answers anyone and needs nothing.
pub const HELLO: &str = "/nexus/api/hello";
/// The authenticated, opt-in WebSocket upgrade.
pub const LIVE: &str = "/nexus/api/live";

/// Every path the backend has, so that a test can hold each to the rules above.
pub const PATHS: &[&str] = &[HELLO, LIVE];

/// What a backend that accepts account sign-in says in [`Hello::has`].
pub const HAS_ACCOUNTS: &str = "accounts";
/// What a backend that keeps plays says in [`Hello::has`].
pub const HAS_PLAYS: &str = "plays";
/// The backend supports the devices-together line and sharing endpoints.
pub const HAS_LIVE: &str = "live";

/// The most of an answer to `hello` that is read. A real `hello` is a tenth of this; a larger
/// answer is not the backend's.
pub const HELLO_MAX_BYTES: usize = 4096;
/// How deep a `hello` may nest arrays and objects, counting its own object as the first.
pub const HELLO_MAX_DEPTH: usize = 16;
/// The longest request target in plain form. Every path above is a fraction of this.
pub const TARGET_MAX_BYTES: usize = 256;
/// The most names `has` may carry, and the longest of them.
pub const HAS_MAX: usize = 32;
pub const HAS_NAME_MAX_BYTES: usize = 32;

// ---------------------------------------------------------------------------------------
// The plain form of a request target
// ---------------------------------------------------------------------------------------

/// Why a request target is not in plain form. Each is final: the request is refused unread.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum NotPlain {
    /// Empty, or longer than [`TARGET_MAX_BYTES`].
    Length,
    /// A backslash, which some servers take for a slash.
    Backslash,
    /// A percent-escape: `%2f`, `%2e`, `%6e`, `%20`, `%00` and every other.
    Escape,
    /// A query (`?`) or a fragment (`#`). The backend's addresses have neither, ever.
    Query,
    /// Two slashes together, anywhere.
    DoubledSlash,
    /// A `.` or `..` segment, anywhere.
    DotSegment,
    /// Not beginning `/nexus/`: another path, another case, the absolute form, `*`.
    Outside,
    /// A byte in a segment that is not a lower-case letter, a digit, `-` or `_`. Every path
    /// of the backend's is spelled with those alone; so this is also what refuses a name with
    /// an extension (`app.js`, `x.png`), a `;`, a space, a control byte and anything beyond
    /// ASCII.
    Byte,
}

/// Whether `target`, a request target exactly as it arrived, is in plain form: it begins
/// `/nexus/`; it has no `.` or `..` segment, no percent-escape, no doubled slash, no
/// backslash, no query and no fragment; and each segment is spelled with lower-case ASCII
/// letters, digits, `-` and `_` alone. A slash may end it (`/nexus/` itself is in plain form).
///
/// The checks are made in the order of [`NotPlain`]'s variants, and the first that fails is
/// the reason given.
pub fn plain(target: &str) -> Result<(), NotPlain> {
    let bytes = target.as_bytes();
    if bytes.is_empty() || bytes.len() > TARGET_MAX_BYTES {
        return Err(NotPlain::Length);
    }
    if bytes.contains(&b'\\') {
        return Err(NotPlain::Backslash);
    }
    if bytes.contains(&b'%') {
        return Err(NotPlain::Escape);
    }
    if bytes.iter().any(|byte| matches!(byte, b'?' | b'#')) {
        return Err(NotPlain::Query);
    }
    if target.contains("//") {
        return Err(NotPlain::DoubledSlash);
    }
    if target.split('/').any(|segment| segment == "." || segment == "..") {
        return Err(NotPlain::DotSegment);
    }
    let Some(rest) = target.strip_prefix(ROOT) else {
        return Err(NotPlain::Outside);
    };
    let spelled = |byte: &u8| matches!(byte, b'a'..=b'z' | b'0'..=b'9' | b'-' | b'_' | b'/');
    if !rest.as_bytes().iter().all(spelled) {
        return Err(NotPlain::Byte);
    }
    Ok(())
}

// ---------------------------------------------------------------------------------------
// hello
// ---------------------------------------------------------------------------------------

/// The backend's id: made at random when its store is first made, and the same for as long
/// as that store lasts (design 6.3). Not secret. Written as 32 lower-case hex digits.
#[derive(Clone, Copy, PartialEq, Eq, Hash)]
pub struct BackendId([u8; 16]);

impl BackendId {
    /// The id made from 16 random bytes, which whoever makes it hands in.
    pub fn from_bytes(bytes: [u8; 16]) -> Self {
        BackendId(bytes)
    }

    /// The id written as 32 lower-case hex digits, and nothing else. Anything else is refused:
    /// upper case too, so that one id has one spelling.
    pub fn from_hex(text: &str) -> Option<Self> {
        let text = text.as_bytes();
        if text.len() != 32 {
            return None;
        }
        let digit = |byte: u8| match byte {
            b'0'..=b'9' => Some(byte - b'0'),
            b'a'..=b'f' => Some(byte - b'a' + 10),
            _ => None,
        };
        let mut bytes = [0u8; 16];
        for (index, pair) in text.chunks_exact(2).enumerate() {
            bytes[index] = (digit(pair[0])? << 4) | digit(pair[1])?;
        }
        Some(BackendId(bytes))
    }

    pub fn to_hex(&self) -> String {
        const DIGITS: &[u8; 16] = b"0123456789abcdef";
        let mut text = String::with_capacity(32);
        for byte in self.0 {
            text.push(DIGITS[usize::from(byte >> 4)] as char);
            text.push(DIGITS[usize::from(byte & 15)] as char);
        }
        text
    }

    pub fn as_bytes(&self) -> &[u8; 16] {
        &self.0
    }
}

impl fmt::Debug for BackendId {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "BackendId({})", self.to_hex())
    }
}

/// The backend's own version, as `MAJOR.MINOR.PATCH`, each any number from 0 to
/// `u32::MAX`. Shown, never used to decide anything: [`Speaks`] is what says whether two
/// sides understand each other. Every `Version` that can be made is written as text that
/// [`Version::parse`] reads back as the same.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct Version {
    pub major: u32,
    pub minor: u32,
    pub patch: u32,
}

impl Version {
    /// Exactly three numbers with a dot between each: digits only, no sign, no leading zero
    /// (but `0` itself), each no more than `u32::MAX`, nothing before or after.
    pub fn parse(text: &str) -> Option<Self> {
        let mut parts = text.split('.');
        let mut number = || -> Option<u32> {
            let part = parts.next()?;
            if part.is_empty() || part.len() > 10 || !part.bytes().all(|byte| byte.is_ascii_digit()) {
                return None;
            }
            if part.len() > 1 && part.starts_with('0') {
                return None;
            }
            part.parse().ok()
        };
        let version = Version { major: number()?, minor: number()?, patch: number()? };
        parts.next().is_none().then_some(version)
    }
}

impl fmt::Display for Version {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{}.{}.{}", self.major, self.minor, self.patch)
    }
}

/// The lowest and highest number of the backend's words that a side understands (design
/// 12.1). Both at least 1, the lowest not above the highest.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct Speaks {
    low: u32,
    high: u32,
}

impl Speaks {
    pub fn new(low: u32, high: u32) -> Option<Self> {
        (low >= 1 && low <= high).then_some(Speaks { low, high })
    }

    pub fn low(&self) -> u32 {
        self.low
    }

    pub fn high(&self) -> u32 {
        self.high
    }

    /// Whether there is at least one protocol number both sides understand.
    pub fn meets(&self, other: &Self) -> bool {
        self.low <= other.high && other.low <= self.high
    }

    /// Whether this side understands `number`.
    pub fn understands(&self, number: u32) -> bool {
        self.low <= number && number <= self.high
    }
}

/// What this version of the library speaks: the numbers it was written to.
pub const SPEAKS: Speaks = Speaks { low: 1, high: 1 };

/// Public ID of the backend that produced this HTTP response.
pub const BACKEND_HEADER: &str = "x-nexus-backend";

/// The backend's answer to `hello`, every field checked.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Hello {
    pub nexus: Version,
    pub id: BackendId,
    pub speaks: Speaks,
    /// What this backend does, by name. A name this version doesn't know is kept, and simply
    /// never offered (design 12.1: an app offers only what the backend has).
    has: Vec<String>,
    /// What Diagnostics starts as for a device whose person has not chosen (14.3): the
    /// admin's default for the whole server. Not secret. `None`: not said, which is "on".
    diagnostics: Option<bool>,
}

/// Why a body is not a valid `hello`. Each is "no backend here".
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum HelloWrong {
    /// Not one JSON object in UTF-8 (every byte of it, in fields this version passes over
    /// too); a key given twice in any object of it, known or not; nested deeper than
    /// [`HELLO_MAX_DEPTH`]; or a known field missing or of the wrong type.
    Form,
    /// `nexus` is not `MAJOR.MINOR.PATCH`.
    Version,
    /// `id` is not 32 lower-case hex digits.
    Id,
    /// `speaks` is not two numbers, each at least 1, the first not above the second.
    Speaks,
    /// `has` holds more than [`HAS_MAX`] names, a name given twice, or a name not spelled
    /// with lower-case letters, digits and `_`, beginning with a letter, of at most
    /// [`HAS_NAME_MAX_BYTES`].
    Has,
}

/// The known fields as they were found, before they are checked.
#[derive(Default)]
struct Fields {
    nexus: Option<String>,
    id: Option<String>,
    speaks: Option<Vec<u32>>,
    has: Option<Vec<String>>,
    diagnostics: Option<bool>,
}

/// Reads one object's keys, refusing any key given twice. Keys are compared as JSON reads
/// them, so `"id"` and `"id"` are the same key.
fn first_time<E: serde::de::Error>(seen: &mut Vec<String>, key: String) -> Result<(), E> {
    if seen.contains(&key) {
        return Err(E::custom("a key given twice"));
    }
    seen.push(key);
    Ok(())
}

/// The whole `hello` object: the four known fields read, every other passed over.
struct Top;

impl<'de> serde::de::Visitor<'de> for Top {
    type Value = Fields;

    fn expecting(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("one object")
    }

    fn visit_map<A: serde::de::MapAccess<'de>>(self, mut map: A) -> Result<Fields, A::Error> {
        let mut fields = Fields::default();
        let mut seen = Vec::new();
        while let Some(key) = map.next_key::<String>()? {
            match key.as_str() {
                "nexus" => fields.nexus = Some(map.next_value()?),
                "id" => fields.id = Some(map.next_value()?),
                "speaks" => fields.speaks = Some(map.next_value()?),
                "has" => fields.has = Some(map.next_value()?),
                "diagnostics" => fields.diagnostics = Some(map.next_value()?),
                _ => map.next_value_seed(PassOver(1))?,
            }
            first_time(&mut seen, key)?;
        }
        Ok(fields)
    }
}

/// A value this version doesn't know, passed over: read to its end, kept nowhere, held to
/// [`HELLO_MAX_DEPTH`] and to one of each key in each object inside it.
struct PassOver(usize);

impl<'de> serde::de::DeserializeSeed<'de> for PassOver {
    type Value = ();

    fn deserialize<D: serde::Deserializer<'de>>(self, deserializer: D) -> Result<(), D::Error> {
        if self.0 > HELLO_MAX_DEPTH {
            return Err(serde::de::Error::custom("nested too deep"));
        }
        deserializer.deserialize_any(self)
    }
}

impl<'de> serde::de::Visitor<'de> for PassOver {
    type Value = ();

    fn expecting(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("any JSON value")
    }

    fn visit_bool<E: serde::de::Error>(self, _: bool) -> Result<(), E> {
        Ok(())
    }

    fn visit_i64<E: serde::de::Error>(self, _: i64) -> Result<(), E> {
        Ok(())
    }

    fn visit_u64<E: serde::de::Error>(self, _: u64) -> Result<(), E> {
        Ok(())
    }

    fn visit_f64<E: serde::de::Error>(self, _: f64) -> Result<(), E> {
        Ok(())
    }

    fn visit_str<E: serde::de::Error>(self, _: &str) -> Result<(), E> {
        Ok(())
    }

    fn visit_unit<E: serde::de::Error>(self) -> Result<(), E> {
        Ok(())
    }

    fn visit_seq<A: serde::de::SeqAccess<'de>>(self, mut seq: A) -> Result<(), A::Error> {
        if self.0 >= HELLO_MAX_DEPTH { return Err(serde::de::Error::custom("nested too deep")); }
        while seq.next_element_seed(PassOver(self.0 + 1))?.is_some() {}
        Ok(())
    }

    fn visit_map<A: serde::de::MapAccess<'de>>(self, mut map: A) -> Result<(), A::Error> {
        if self.0 >= HELLO_MAX_DEPTH { return Err(serde::de::Error::custom("nested too deep")); }
        let mut seen = Vec::new();
        while let Some(key) = map.next_key::<String>()? {
            map.next_value_seed(PassOver(self.0 + 1))?;
            first_time(&mut seen, key)?;
        }
        Ok(())
    }
}

fn has_name(name: &str) -> bool {
    let bytes = name.as_bytes();
    !bytes.is_empty()
        && bytes.len() <= HAS_NAME_MAX_BYTES
        && bytes[0].is_ascii_lowercase()
        && bytes.iter().all(|byte| matches!(byte, b'a'..=b'z' | b'0'..=b'9' | b'_'))
}

fn has_list(has: Vec<String>) -> Option<Vec<String>> {
    if has.len() > HAS_MAX || !has.iter().all(|name| has_name(name)) {
        return None;
    }
    let mut seen: Vec<&str> = Vec::with_capacity(has.len());
    for name in &has {
        if seen.contains(&name.as_str()) {
            return None;
        }
        seen.push(name);
    }
    Some(has)
}

impl Hello {
    /// The stage-one answer of a backend with account sign-in enabled.
    pub fn for_accounts(nexus: Version, id: BackendId, speaks: Speaks) -> Self {
        Self { nexus, id, speaks, has: vec![HAS_ACCOUNTS.to_owned()], diagnostics: None }
    }

    /// A `hello` for the backend to send. `None` if `has` breaks the rules [`Hello::read`]
    /// holds an answer to, so that the backend cannot send what no app would take.
    pub fn new(nexus: Version, id: BackendId, speaks: Speaks, has: &[&str]) -> Option<Self> {
        let has = has_list(has.iter().map(|name| name.to_string()).collect())?;
        Some(Hello { nexus, id, speaks, has, diagnostics: None })
    }

    /// The same `hello`, saying what Diagnostics starts as on a device whose person has not
    /// chosen (14.3: the admin's default for the whole server).
    pub fn with_diagnostics_default(self, on: bool) -> Self {
        Hello { diagnostics: Some(on), ..self }
    }

    /// What Diagnostics starts as on a device whose person has not chosen, if this backend
    /// said; `None` is "on" (`diag::enabled`). The device's own choice always wins.
    pub fn diagnostics_default(&self) -> Option<bool> {
        self.diagnostics
    }

    /// Reads a complete body as a `hello`: every byte of it UTF-8, one JSON object, no key
    /// given twice, every known field present and right, other fields passed over.
    pub fn read(body: &Body) -> Result<Self, HelloWrong> {
        let text = std::str::from_utf8(&body.0).map_err(|_| HelloWrong::Form)?;
        let mut deserializer = serde_json::Deserializer::from_str(text);
        let fields = serde::Deserializer::deserialize_map(&mut deserializer, Top).map_err(|_| HelloWrong::Form)?;
        deserializer.end().map_err(|_| HelloWrong::Form)?;
        let (Some(nexus), Some(id), Some(speaks), Some(has)) = (fields.nexus, fields.id, fields.speaks, fields.has) else {
            return Err(HelloWrong::Form);
        };
        let nexus = Version::parse(&nexus).ok_or(HelloWrong::Version)?;
        let id = BackendId::from_hex(&id).ok_or(HelloWrong::Id)?;
        let speaks = match speaks[..] {
            [low, high] => Speaks::new(low, high).ok_or(HelloWrong::Speaks)?,
            _ => return Err(HelloWrong::Speaks),
        };
        let has = has_list(has).ok_or(HelloWrong::Has)?;
        Ok(Hello { nexus, id, speaks, has, diagnostics: fields.diagnostics })
    }

    /// The body the backend sends: what [`Hello::read`] reads back as this same `hello`.
    pub fn to_json(&self) -> String {
        let mut hello = serde_json::json!({
            "nexus": self.nexus.to_string(),
            "id": self.id.to_hex(),
            "speaks": [self.speaks.low, self.speaks.high],
            "has": self.has,
        });
        if let (Some(on), Some(object)) = (self.diagnostics, hello.as_object_mut()) {
            object.insert("diagnostics".to_owned(), serde_json::Value::Bool(on));
        }
        hello.to_string()
    }

    /// What this backend does, by name, as it said.
    pub fn has(&self) -> &[String] {
        &self.has
    }

    /// Whether this backend says it does `name`.
    pub fn does(&self, name: &str) -> bool {
        self.has.iter().any(|have| have == name)
    }
}

// ---------------------------------------------------------------------------------------
// Telling the backend from anything else
// ---------------------------------------------------------------------------------------

/// The whole body of an answer, read to its end, and no larger than [`HELLO_MAX_BYTES`]. It
/// can only be made by [`Body::read`], so whatever holds one holds a body that was neither
/// cut short nor cut to fit.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Body(Vec<u8>);

/// Why a body was not had whole.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum BodyWrong {
    /// Larger than [`HELLO_MAX_BYTES`]: reading stopped at the first byte past it.
    TooLarge,
    /// Reading it failed before its end.
    Cut,
}

impl Body {
    /// Reads `source` to its end: the transport's own reader for the body, after it has undone
    /// any compression, and **not a copy of the body cut to a size**. Reads at most one byte
    /// past [`HELLO_MAX_BYTES`], so a body of any size costs no more than that.
    pub fn read(source: impl Read) -> Result<Self, BodyWrong> {
        let mut bytes = Vec::new();
        let limit = HELLO_MAX_BYTES as u64 + 1;
        source.take(limit).read_to_end(&mut bytes).map_err(|_| BodyWrong::Cut)?;
        if bytes.len() > HELLO_MAX_BYTES {
            return Err(BodyWrong::TooLarge);
        }
        Ok(Body(bytes))
    }

    pub fn bytes(&self) -> &[u8] {
        &self.0
    }
}

/// Why an answer is not the backend's.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum NoBackend {
    /// A 3xx: a music server left to answer under `/nexus/` redirects to its own web app. A
    /// redirect is an answer, never a place to go.
    Redirect,
    /// Any other status but 200: Navidrome's 405 for a method other than GET, a proxy's 404,
    /// 502 or 403, and every other.
    Status(u16),
    /// A 200 with no body at all.
    Empty,
    /// A 200 with a body larger than [`HELLO_MAX_BYTES`].
    TooLarge,
    /// A 200 whose body could not be read to its end.
    Cut,
    /// A 200 whose body is not a valid `hello`: HTML, the music server's XML or JSON, or a
    /// `hello` wrong in a known field.
    NotHello(HelloWrong),
}

/// What an answer to `hello` says is at the address.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Found {
    Backend(Hello),
    NoBackend(NoBackend),
}

/// What an answer to `GET /nexus/api/hello` says is at the address, from its status and its
/// body alone (design 6.1 and 12.1, as the lead has ruled):
///
/// - **"This is the backend" only for status 200 with a complete body that is a valid
///   `hello`** ([`Hello::read`]).
/// - **Any other status is "no backend here", whatever the body**, and the body is not read.
/// - **No header is required or trusted**: not `Content-Type`, not `Location`.
/// - **A redirect is never followed**: the transport must hand in the 3xx itself, and it is
///   "no backend here".
///
/// `body` is the transport's reader for the body (see [`Body::read`]).
pub fn classify(status: u16, body: impl Read) -> Found {
    let refused = Found::NoBackend;
    if (300..400).contains(&status) {
        return refused(NoBackend::Redirect);
    }
    if status != 200 {
        return refused(NoBackend::Status(status));
    }
    let body = match Body::read(body) {
        Ok(body) => body,
        Err(BodyWrong::TooLarge) => return refused(NoBackend::TooLarge),
        Err(BodyWrong::Cut) => return refused(NoBackend::Cut),
    };
    if body.0.is_empty() {
        return refused(NoBackend::Empty);
    }
    match Hello::read(&body) {
        Ok(hello) => Found::Backend(hello),
        Err(wrong) => refused(NoBackend::NotHello(wrong)),
    }
}
