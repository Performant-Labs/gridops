//! Which protocol v2 requests a mirror may answer.
//!
//! Only a `fetch` at `deepen 1` (what `actions/checkout` runs by default),
//! for SHA-1 objects, with arguments the cache knows: nothing that filters,
//! deepens by date or by ref, or asks for refs by name. Anything else is
//! GitHub's to answer.

/// A fetch the cache may answer from a mirror.
pub(super) struct Fetch {
    /// The objects it asks for, lowercase hex.
    pub(super) wants: Vec<String>,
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

/// The fetch `body` asks for, when a mirror may answer it.
pub(super) fn servable(body: &[u8]) -> Option<Fetch> {
    let mut packets = Packets(body);
    let Packet::Data(command) = packets.next()? else {
        return None;
    };
    if text(command)? != "command=fetch" {
        return None;
    }
    // Capabilities, up to the delimiter.
    loop {
        match packets.next()? {
            Packet::Delimiter => break,
            Packet::Data(line) => {
                let line = text(line)?;
                let known = line.starts_with("agent=")
                    || line.starts_with("session-id=")
                    || line == "object-format=sha1";
                if !known {
                    return None;
                }
            }
            Packet::Flush => return None,
        }
    }
    // Arguments, up to the flush that ends the request.
    let mut wants = Vec::new();
    let mut depth_one = false;
    loop {
        match packets.next()? {
            Packet::Flush => break,
            Packet::Data(line) => {
                let line = text(line)?;
                match line.split_once(' ') {
                    Some(("want", id)) => wants.push(object_id(id)?),
                    Some(("have" | "shallow", id)) => {
                        object_id(id)?;
                    }
                    Some(("deepen", "1")) => depth_one = true,
                    None if matches!(
                        line,
                        "done"
                            | "thin-pack"
                            | "no-progress"
                            | "include-tag"
                            | "ofs-delta"
                            | "sideband-all"
                            | "wait-for-done"
                    ) => {}
                    // `deepen <n>`, `deepen-since`, `deepen-not`,
                    // `deepen-relative`, `filter`, `want-ref`,
                    // `packfile-uris`, and whatever comes next.
                    _ => return None,
                }
            }
            Packet::Delimiter => return None,
        }
    }
    if !packets.0.is_empty() || !depth_one || wants.is_empty() {
        return None;
    }
    Some(Fetch { wants })
}
