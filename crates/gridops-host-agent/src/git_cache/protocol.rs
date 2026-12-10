//! Which protocol v2 requests a mirror may answer.
//!
//! A `fetch` for SHA-1 objects, with arguments the cache knows: every shape
//! `actions/checkout` sends (`deepen 1`, `deepen <n>`, no `deepen` at all,
//! `--unshallow` and `--deepen`, `deepen-since`, tag following, the `filter`s
//! upload-pack takes). Nothing that names a ref (`want-ref`, `deepen-not`:
//! the mirror keeps no branch or tag refs, so it would resolve them stale),
//! nothing it does not know. Anything else is GitHub's to answer.
//!
//! Pure parsing: no I/O. Which mirror state a fetch needs is data
//! ([`Fetch::history`]); the store decides how to get there.
//!
//! The cache's own `ls-refs`, for a warm-up (#323), is built and read here
//! too ([`ls_refs`], [`listed`]): it names the prefixes it lists, which
//! `git ls-remote` does not, so GitHub sends no pull request refs.

use std::fmt;

/// What `git fetch --unshallow` sends as its depth: git's `INFINITE_DEPTH`.
const UNSHALLOW_DEPTH: u32 = 0x7fff_ffff;
/// The longest argument word repeated in a log line.
const MAX_SHOWN: usize = 40;

/// A fetch the cache may answer from a mirror.
pub(super) struct Fetch {
    /// The objects it asks for, lowercase hex.
    pub(super) wants: Vec<String>,
    /// Whether it needs history beyond depth 1, which only a mirror that is
    /// not shallow holds.
    pub(super) history: bool,
    /// What it asks for, for the log line.
    pub(super) shape: Shape,
}

/// Why a mirror may not answer a request.
pub(super) enum Unservable {
    /// Not a `fetch` at all (a ref listing, say): always GitHub's.
    NotAFetch,
    /// A fetch the cache does not answer, and why.
    Fetch(String),
}

/// The shape of a fetch, as the log names it.
pub(super) struct Shape {
    depth: Depth,
    /// `include-tag`: tags come with what they point to.
    tags: bool,
    /// The filter spec, when there is one.
    filter: Option<String>,
}

/// How much history a fetch asks for.
enum Depth {
    /// No `deepen`: the whole history of each want.
    Full,
    /// `deepen 1`: what `actions/checkout` asks for by default.
    One,
    /// `deepen <n>`, from the wants.
    Deepen(u32),
    /// `deepen <n>` with `deepen-relative`: `n` more than the client has.
    Relative(u32),
    /// `deepen 2147483647` from a shallow client: `--unshallow`.
    Unshallow,
    /// `deepen-since <time>`.
    Since,
}

impl fmt::Display for Shape {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self.depth {
            Depth::Full => f.write_str("full")?,
            Depth::One => f.write_str("depth-1")?,
            Depth::Deepen(depth) => write!(f, "deepen {depth}")?,
            Depth::Relative(depth) => write!(f, "deepen +{depth}")?,
            Depth::Unshallow => f.write_str("unshallow")?,
            Depth::Since => f.write_str("deepen-since")?,
        }
        if self.tags {
            f.write_str(", tags")?;
        }
        if let Some(filter) = &self.filter {
            write!(f, ", filter {filter}")?;
        }
        Ok(())
    }
}

/// One pkt-line.
enum Packet<'a> {
    Flush,
    Delimiter,
    Data(&'a [u8]),
}

/// The pkt-lines of a request body.
struct Packets<'a>(&'a [u8]);

impl<'a> Packets<'a> {
    /// The next packet; `None` at the end or on a malformed one.
    fn next(&mut self) -> Option<Packet<'a>> {
        let length = self.0.get(..4)?;
        let length = usize::from_str_radix(std::str::from_utf8(length).ok()?, 16).ok()?;
        let packet = match length {
            0 => Packet::Flush,
            1 => Packet::Delimiter,
            // A response-end packet (0002) has no place in a request.
            2 | 3 => return None,
            _ => Packet::Data(self.0.get(4..length)?),
        };
        self.0 = self.0.get(length.max(4)..)?;
        Some(packet)
    }
}

/// A line's text, without the LF git may end it with.
fn text(line: &[u8]) -> Option<&str> {
    let line = std::str::from_utf8(line).ok()?;
    Some(line.strip_suffix('\n').unwrap_or(line))
}

fn object_id(value: &str) -> Option<String> {
    (value.len() == 40 && value.bytes().all(|byte| byte.is_ascii_hexdigit()))
        .then(|| value.to_ascii_lowercase())
}

/// A positive decimal number that fits upload-pack's `int`, as it reads a
/// depth.
fn positive(value: &str) -> Option<u32> {
    value
        .bytes()
        .all(|byte| byte.is_ascii_digit())
        .then(|| value.parse().ok())
        .flatten()
        .filter(|&number| number > 0 && number <= UNSHALLOW_DEPTH)
}

/// A filter spec the mirror's upload-pack takes and answers as GitHub does:
/// `blob:none`, `blob:limit=<n>[kmg]`, `tree:<n>`. Not `sparse:` (it reads a
/// ref or a file of the server's) nor `combine:`.
fn known_filter(spec: &str) -> bool {
    if spec == "blob:none" {
        return true;
    }
    if let Some(limit) = spec.strip_prefix("blob:limit=") {
        let digits = limit
            .strip_suffix(['k', 'm', 'g', 'K', 'M', 'G'])
            .unwrap_or(limit);
        return !digits.is_empty() && digits.bytes().all(|byte| byte.is_ascii_digit());
    }
    spec.strip_prefix("tree:")
        .is_some_and(|depth| !depth.is_empty() && depth.bytes().all(|byte| byte.is_ascii_digit()))
}

/// The first word of `line`, short enough to log: what a refusal names,
/// never a value the request carries.
fn keyword(line: &str) -> String {
    line.split([' ', '='])
        .next()
        .unwrap_or_default()
        .chars()
        .take(MAX_SHOWN)
        .collect()
}

fn refuse(why: impl Into<String>) -> Unservable {
    Unservable::Fetch(why.into())
}

/// The arguments of a fetch, as read.
#[derive(Default)]
struct Arguments {
    wants: Vec<String>,
    shallows: usize,
    depth: Option<u32>,
    relative: bool,
    since: bool,
    tags: bool,
    filter: Option<String>,
}

impl Arguments {
    /// Reads one argument line; `Err` when the mirror may not answer it.
    fn read(&mut self, line: &str) -> Result<(), Unservable> {
        let malformed = || refuse(format!("a malformed `{}` line", keyword(line)));
        match line.split_once(' ') {
            Some(("want", id)) => self.wants.push(object_id(id).ok_or_else(malformed)?),
            Some(("have", id)) => {
                object_id(id).ok_or_else(malformed)?;
            }
            Some(("shallow", id)) => {
                object_id(id).ok_or_else(malformed)?;
                self.shallows += 1;
            }
            Some(("deepen", depth)) if self.depth.is_none() => {
                self.depth = Some(positive(depth).ok_or_else(malformed)?);
            }
            Some(("deepen-since", time)) if !self.since => {
                positive(time).ok_or_else(malformed)?;
                self.since = true;
            }
            Some(("filter", spec)) if self.filter.is_none() => {
                if !known_filter(spec) {
                    return Err(refuse("a filter the mirror does not answer as GitHub does"));
                }
                self.filter = Some(spec.to_owned());
            }
            Some(("want-ref" | "deepen-not", _)) => {
                return Err(refuse(format!(
                    "`{}`, which names a ref the mirror does not keep",
                    keyword(line)
                )));
            }
            None if line == "deepen-relative" => self.relative = true,
            None if line == "include-tag" => self.tags = true,
            None if matches!(
                line,
                "done"
                    | "thin-pack"
                    | "no-progress"
                    | "ofs-delta"
                    | "sideband-all"
                    | "wait-for-done"
            ) => {}
            // `packfile-uris`, a repeated `deepen` or `filter`, and whatever
            // comes next.
            _ => {
                return Err(refuse(format!(
                    "the argument `{}`, which the cache does not know",
                    keyword(line)
                )));
            }
        }
        Ok(())
    }

    /// The fetch these arguments ask for.
    fn fetch(self) -> Result<Fetch, Unservable> {
        if self.wants.is_empty() {
            return Err(refuse("no `want`"));
        }
        let depth = match (self.depth, self.since, self.relative) {
            (None, false, false) => Depth::Full,
            (Some(1), false, false) => Depth::One,
            (Some(UNSHALLOW_DEPTH), false, false) if self.shallows > 0 => Depth::Unshallow,
            (Some(depth), false, false) => Depth::Deepen(depth),
            (Some(depth), false, true) => Depth::Relative(depth),
            (None, true, false) => Depth::Since,
            // upload-pack refuses these; GitHub says why.
            _ => {
                return Err(refuse(
                    "a combination of `deepen` arguments git never sends",
                ));
            }
        };
        Ok(Fetch {
            wants: self.wants,
            history: !matches!(depth, Depth::One),
            shape: Shape {
                depth,
                tags: self.tags,
                filter: self.filter,
            },
        })
    }
}

/// The fetch `body` asks for, when a mirror may answer it; otherwise why not.
pub(super) fn servable(body: &[u8]) -> Result<Fetch, Unservable> {
    let mut packets = Packets(body);
    let command = match packets.next() {
        Some(Packet::Data(command)) => text(command),
        _ => None,
    };
    if command != Some("command=fetch") {
        return Err(Unservable::NotAFetch);
    }
    let malformed = || refuse("a malformed request");
    // Capabilities, up to the delimiter.
    loop {
        match packets.next().ok_or_else(malformed)? {
            Packet::Delimiter => break,
            Packet::Data(line) => {
                let line = text(line).ok_or_else(malformed)?;
                let known = line.starts_with("agent=")
                    || line.starts_with("session-id=")
                    || line == "object-format=sha1";
                if !known {
                    return Err(refuse(format!(
                        "the capability `{}`, which the cache does not know",
                        keyword(line)
                    )));
                }
            }
            Packet::Flush => return Err(malformed()),
        }
    }
    // Arguments, up to the flush that ends the request.
    let mut arguments = Arguments::default();
    loop {
        match packets.next().ok_or_else(malformed)? {
            Packet::Flush => break,
            Packet::Data(line) => arguments.read(text(line).ok_or_else(malformed)?)?,
            Packet::Delimiter => return Err(malformed()),
        }
    }
    if !packets.0.is_empty() {
        return Err(malformed());
    }
    arguments.fetch()
}

/// A protocol v2 `ls-refs` request for the refs whose names start with one
/// of `prefixes`, symbolic ones with their targets.
pub(super) fn ls_refs(prefixes: &[&str]) -> Vec<u8> {
    let mut body = Vec::new();
    data(&mut body, "command=ls-refs\n");
    body.extend_from_slice(b"0001");
    data(&mut body, "symrefs\n");
    for prefix in prefixes {
        data(&mut body, &format!("ref-prefix {prefix}\n"));
    }
    body.extend_from_slice(b"0000");
    body
}

/// Appends `line` to `body` as one pkt-line.
fn data(body: &mut Vec<u8>, line: &str) {
    body.extend_from_slice(format!("{:04x}", line.len() + 4).as_bytes());
    body.extend_from_slice(line.as_bytes());
}

/// The refs an `ls-refs` answer lists, `(name, object id)`, leaving out an
/// unborn `HEAD`; `None` when `body` is not such an answer.
pub(super) fn listed(body: &[u8]) -> Option<Vec<(String, String)>> {
    let mut packets = Packets(body);
    let mut refs = Vec::new();
    loop {
        match packets.next()? {
            Packet::Flush => return packets.0.is_empty().then_some(refs),
            Packet::Delimiter => return None,
            Packet::Data(line) => {
                // `<oid> <name>[ symref-target:<name>][ peeled:<oid>]`, or
                // `unborn HEAD …`.
                let mut words = text(line)?.split(' ');
                let (id, name) = (words.next()?, words.next()?);
                if let Some(id) = object_id(id) {
                    refs.push((name.to_owned(), id));
                } else if id != "unborn" {
                    return None;
                }
            }
        }
    }
}
