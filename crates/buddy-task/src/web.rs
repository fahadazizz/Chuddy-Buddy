//! Web addresses, read structurally: the host an address or a typed line
//! goes to (safety.rs asks before going to one nobody gave).

/// The host (with its port) a web address goes to, or None if `w` isn't
/// one. `typed`: also a bare "example.com" or "10.0.0.5:8080/x", which an
/// address bar takes but Open doesn't.
pub fn web_host(w: &str, typed: bool) -> Option<String> {
    let l = w.trim().trim_matches('"').to_lowercase();
    let rest = l
        .split_once("://")
        .map(|(_, r)| r)
        .or_else(|| l.starts_with("www.").then_some(l.as_str()))
        .or_else(|| (typed && bare_domain(&l)).then_some(l.as_str()))?;
    let host = rest
        .split(['/', '?', '#'])
        .next()
        .unwrap_or("")
        .rsplit('@')
        .next()
        .unwrap_or("");
    let bare = host.strip_prefix("www.").unwrap_or(host);
    (!bare.is_empty()).then(|| bare.to_owned())
}

/// "example.com" or "example.com/page" typed bare: one word, a dot, and a
/// last label of letters that isn't a common file extension.
fn bare_domain(l: &str) -> bool {
    const FILES: &[&str] = &[
        "txt", "csv", "md", "pdf", "doc", "docx", "xls", "xlsx", "ppt", "pptx", "json", "xml",
        "png", "jpg", "jpeg", "gif", "log", "html", "htm", "zip", "rar", "py", "rs", "js", "ts",
        "exe", "msi", "bat", "cmd", "ps1", "ini", "cfg", "toml", "yaml", "yml", "mp3", "mp4",
        "wav", "lnk", "rtf", "odt", "bmp", "svg", "dll", "sys", "c", "h", "cpp", "java",
    ];
    if l.contains(char::is_whitespace) || l.contains('\\') {
        return false;
    }
    let host = l.split('/').next().unwrap_or("");
    // A port ("localhost:8080", "10.0.0.5:3000"); any other colon (a drive,
    // "C:") is not an address.
    let host = match host.split_once(':') {
        Some((h, port)) if !port.is_empty() && port.chars().all(|c| c.is_ascii_digit()) => {
            if h == "localhost" {
                return true;
            }
            h
        }
        Some(_) => return false,
        None => host,
    };
    let labels: Vec<&str> = host.split('.').collect();
    if labels.len() == 4
        && labels
            .iter()
            .all(|p| !p.is_empty() && p.len() <= 3 && p.chars().all(|c| c.is_ascii_digit()))
    {
        return true;
    }
    let Some((head, tld)) = host.rsplit_once('.') else {
        return false;
    };
    !head.is_empty()
        && (2..=24).contains(&tld.len())
        && tld.chars().all(|c| c.is_ascii_alphabetic())
        && !FILES.contains(&tld)
}

#[cfg(test)]
mod tests {
    use super::web_host;

    #[test]
    fn the_host_is_read_from_addresses_and_bare_domains_but_not_files() {
        assert_eq!(
            web_host("https://www.Example.com/a?b", false).as_deref(),
            Some("example.com")
        );
        assert_eq!(
            web_host("http://user@site.test:8080/x", false).as_deref(),
            Some("site.test:8080")
        );
        assert_eq!(
            web_host("example.org/page", true).as_deref(),
            Some("example.org")
        );
        assert_eq!(
            web_host("example.org/page", false),
            None,
            "bare only when typed"
        );
        assert_eq!(
            web_host("localhost:3000", true).as_deref(),
            Some("localhost:3000")
        );
        assert_eq!(
            web_host("10.0.0.5:80", true).as_deref(),
            Some("10.0.0.5:80")
        );
        assert_eq!(web_host("notes.txt", true), None);
        assert_eq!(web_host("C:\\x\\y.html", true), None);
        assert_eq!(web_host("two words.com", true), None);
    }
}
