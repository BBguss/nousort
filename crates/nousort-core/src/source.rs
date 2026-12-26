//! Where a file was downloaded from. Windows keeps that in the
//! `Zone.Identifier` stream as full addresses; only the host names ever leave
//! this module, so no address with a query string can reach a log or a file.

/// Longest `Zone.Identifier` looked at.
pub const MAX_ZONE: usize = 64 * 1024;

/// Host names a download came from, lowercase and without `www.`.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Source {
    /// The page the download was started on.
    pub page: Option<String>,
    /// The server the file itself came from (often a content server).
    pub file: Option<String>,
}

impl Source {
    /// The name shown and used for `{source}`: the page, else the server.
    pub fn name(&self) -> Option<&str> {
        self.page.as_deref().or(self.file.as_deref())
    }

    /// Did the download come from `host` or a subdomain of it? Both the page
    /// and the server count. `host` may be pasted as a full address.
    pub fn matches(&self, host: &str) -> bool {
        let Some(want) = clean_host(host) else { return false };
        [&self.page, &self.file].into_iter().flatten().any(|h| {
            h.strip_suffix(want.as_str()).is_some_and(|before| before.is_empty() || before.ends_with('.'))
        })
    }
}

/// Read the contents of a `Zone.Identifier` stream. `None` when it names no host.
pub fn parse_zone(bytes: &[u8]) -> Option<Source> {
    let bytes = &bytes[..bytes.len().min(MAX_ZONE)];
    let text = match bytes {
        [0xFF, 0xFE, rest @ ..] => {
            let units: Vec<u16> = rest.as_chunks::<2>().0.iter().map(|b| u16::from_le_bytes(*b)).collect();
            String::from_utf16_lossy(&units)
        }
        _ => String::from_utf8_lossy(bytes).into_owned(),
    };
    let mut s = Source::default();
    for line in text.lines() {
        let Some((key, url)) = line.split_once('=') else { continue };
        match key.trim().to_ascii_lowercase().as_str() {
            "referrerurl" => s.page = host_of(url),
            "hosturl" => s.file = host_of(url),
            _ => {}
        }
    }
    s.name().is_some().then_some(s)
}

/// Host of a web address (`blob:` addresses too); `None` for anything else.
fn host_of(url: &str) -> Option<String> {
    let url = url.trim();
    let url = strip_prefix_ci(url, "blob:").unwrap_or(url);
    let rest = ["https://", "http://", "ftp://"].iter().find_map(|p| strip_prefix_ci(url, p))?;
    host_part(rest)
}

/// A host as the user typed or pasted it, in the form used for comparing;
/// `None` when it cannot be a host name.
pub fn clean_host(text: &str) -> Option<String> {
    let t = text.trim();
    let t = t.split_once("://").map_or(t, |(_, rest)| rest);
    host_part(t.strip_prefix("*.").unwrap_or(t))
}

fn strip_prefix_ci<'a>(s: &'a str, prefix: &str) -> Option<&'a str> {
    s.get(..prefix.len()).filter(|p| p.eq_ignore_ascii_case(prefix)).map(|_| &s[prefix.len()..])
}

/// `user@www.Example.com:443/path?query` → `example.com`.
fn host_part(rest: &str) -> Option<String> {
    let end = rest.find(['/', '\\', '?', '#']).unwrap_or(rest.len());
    let host = rest[..end].rsplit('@').next().unwrap_or("");
    let host = host.split(':').next().unwrap_or("").trim_end_matches('.').to_lowercase();
    let host = host.strip_prefix("www.").unwrap_or(&host);
    let ok = !host.is_empty()
        && host.len() <= 253
        && host.split('.').all(|l| !l.is_empty() && l.chars().all(|c| c.is_alphanumeric() || c == '-' || c == '_'));
    ok.then(|| host.to_string())
}

#[cfg(test)]
mod tests {
    use super::*;

    const ZONE: &str = "[ZoneTransfer]\r\nZoneId=3\r\nReferrerUrl=https://github.com/owner/repo?tab=x\r\n\
        HostUrl=https://user:pw@Objects.GitHubUserContent.com:443/f/1.zip?X-Token=secret&e=1\r\n";

    #[test]
    fn only_hosts_are_kept() {
        let s = parse_zone(ZONE.as_bytes()).unwrap();
        assert_eq!(s.page.as_deref(), Some("github.com"));
        assert_eq!(s.file.as_deref(), Some("objects.githubusercontent.com"));
        assert_eq!(s.name(), Some("github.com"));
        let shown = format!("{s:?}");
        assert!(!shown.contains("secret") && !shown.contains("pw") && !shown.contains("owner"), "{shown}");
    }

    #[test]
    fn matches_page_server_and_subdomains() {
        let s = parse_zone(ZONE.as_bytes()).unwrap();
        for yes in ["github.com", "GitHub.com", "githubusercontent.com", "https://www.github.com/x?y", "*.github.com", " github.com "] {
            assert!(s.matches(yes), "{yes}");
        }
        for no in ["hub.com", "example.com", "gist.github.com", "", "*", "git hub.com"] {
            assert!(!s.matches(no), "{no}");
        }
    }

    #[test]
    fn streams_without_a_host() {
        for none in [
            "",
            "[ZoneTransfer]\nZoneId=3",
            "[ZoneTransfer]\nHostUrl=about:internet",
            "HostUrl=file:///C:/x/y.zip",
            "HostUrl=https://",
            "HostUrl=https://[2001:db8::1]/x",
            "HostUrl=https://a b/x",
            "HostUrl=https://bad..host/x",
        ] {
            assert_eq!(parse_zone(none.as_bytes()), None, "{none}");
        }
        assert_eq!(parse_zone(b"HostUrl=\xff\xfe\x00https://x"), None);
    }

    #[test]
    fn other_forms_are_read() {
        let s = parse_zone(b"hosturl = blob:https://Drive.Google.com/abc").unwrap();
        assert_eq!(s.name(), Some("drive.google.com"));
        let wide: Vec<u8> =
            [0xFF, 0xFE].into_iter().chain("HostUrl=http://www.example.com./f".encode_utf16().flat_map(u16::to_le_bytes)).collect();
        assert_eq!(parse_zone(&wide).unwrap().name(), Some("example.com"));
    }

    #[test]
    fn typed_hosts() {
        assert_eq!(clean_host("WhatsApp.com").as_deref(), Some("whatsapp.com"));
        assert_eq!(clean_host("http://intranet/files").as_deref(), Some("intranet"));
        assert_eq!(clean_host("not a host"), None);
        assert_eq!(clean_host("a..b"), None);
    }
}
