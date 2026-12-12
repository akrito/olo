//! What changed in a package, from its packaging's history: pacman's
//! packages carry no changelog. Arch's are on Arch's GitLab, one project
//! a package base ([`arch_commits`]); CachyOS's own (its `cachyos`
//! repository) in its CachyOS-PKGBUILDS repository on GitHub, a folder a
//! package base ([`cachyos_commits`]). CachyOS's builds of Arch's
//! packages for newer processors (`cachyos-extra-znver4` and the like)
//! are Arch's packaging, and have Arch's history.

use serde::Deserialize;

/// A change to a package's packaging.
#[derive(Debug, Clone, PartialEq)]
pub struct Commit {
    /// Seconds since the epoch.
    pub when: i64,
    pub author: String,
    /// Its message: its first line what it did ("upgpkg: 5.3.20-1").
    pub text: String,
}

/// Where Arch's GitLab answers with `base`'s packaging's commits, newest
/// first. (A project's path is the package base as Arch's devtools make
/// it: `+` between two words a dash, any other `plus`; what else a path
/// can't hold a dash; `tree` is `unix-tree`.)
pub fn arch_commits(base: &str) -> String {
    let mut path = String::new();
    let chars: Vec<char> = base.chars().collect();
    for (i, &c) in chars.iter().enumerate() {
        if c == '+' {
            let before = i > 0 && chars[i - 1].is_ascii_alphanumeric();
            let after = chars.get(i + 1).is_some_and(|c| c.is_ascii_alphabetic());
            path.push_str(if before && after { "-" } else { "plus" });
        } else if c.is_ascii_alphanumeric() || "_-.".contains(c) {
            path.push(c);
        } else {
            path.push('-');
        }
    }
    while path.contains("--") || path.contains("__") || path.contains("-_") || path.contains("_-") {
        path = path.replace("--", "-").replace("__", "-").replace("-_", "-").replace("_-", "-");
    }
    if path == "tree" {
        path = "unix-tree".into();
    }
    format!("https://gitlab.archlinux.org/api/v4/projects/archlinux%2Fpackaging%2Fpackages%2F{path}/repository/commits?ref_name=main&per_page=30")
}

/// Where GitHub answers with the commits to CachyOS's packaging of
/// `base`, newest first.
pub fn cachyos_commits(base: &str) -> String {
    // (A `+` in a query is a space.)
    format!("https://api.github.com/repos/CachyOS/CachyOS-PKGBUILDS/commits?path={}&per_page=30", base.replace('+', "%2B"))
}

/// GitLab's answer read.
pub fn read_arch(json: &str) -> Result<Vec<Commit>, String> {
    #[derive(Deserialize)]
    struct C {
        message: String,
        author_name: String,
        committed_date: String,
    }
    let list: Vec<C> = serde_json::from_str(json).map_err(|e| e.to_string())?;
    Ok(list.into_iter().map(|c| Commit { when: unix(&c.committed_date).unwrap_or(0), author: c.author_name, text: c.message.trim().to_owned() }).collect())
}

/// GitHub's answer read.
pub fn read_cachyos(json: &str) -> Result<Vec<Commit>, String> {
    #[derive(Deserialize)]
    struct Who {
        name: String,
        date: String,
    }
    #[derive(Deserialize)]
    struct Inner {
        author: Who,
        message: String,
    }
    #[derive(Deserialize)]
    struct C {
        commit: Inner,
    }
    let list: Vec<C> = serde_json::from_str(json).map_err(|e| e.to_string())?;
    Ok(list.into_iter().map(|c| Commit { when: unix(&c.commit.author.date).unwrap_or(0), author: c.commit.author.name, text: c.commit.message.trim().to_owned() }).collect())
}

/// An RFC 3339 time ("2026-09-15T21:51:33.000+02:00", "…Z") in seconds
/// since the epoch.
fn unix(text: &str) -> Option<i64> {
    let (date, rest) = text.split_once('T')?;
    let mut d = date.split('-').map(|p| p.parse::<i64>().ok());
    let (y, m, day) = (d.next()??, d.next()??, d.next()??);
    let (clock, offset) = match rest.find(['Z', '+', '-']) {
        Some(i) => (&rest[..i], &rest[i..]),
        None => (rest, "Z"),
    };
    let mut c = clock.split(':');
    let (h, min) = (c.next()?.parse::<i64>().ok()?, c.next()?.parse::<i64>().ok()?);
    let s = c.next().and_then(|s| s.split('.').next()?.parse::<i64>().ok()).unwrap_or(0);
    let off = if offset == "Z" {
        0
    } else {
        let sign = if offset.starts_with('-') { -1 } else { 1 };
        let (oh, om) = offset[1..].split_once(':')?;
        sign * (oh.parse::<i64>().ok()? * 3600 + om.parse::<i64>().ok()? * 60)
    };
    // Days from the civil date (Howard Hinnant's).
    let y = if m <= 2 { y - 1 } else { y };
    let era = y.div_euclid(400);
    let yoe = y - era * 400;
    let doy = (153 * (if m > 2 { m - 3 } else { m + 9 }) + 2) / 5 + day - 1;
    let doe = yoe * 365 + yoe / 4 - yoe / 100 + doy;
    let days = era * 146_097 + doe - 719_468;
    Some(days * 86_400 + h * 3600 + min * 60 + s - off)
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Both hosts' answers read as they come (their times with an offset
    /// and in UTC), and a package base made into GitLab's path for it.
    #[test]
    fn packaging_histories_read() {
        let arch = r#"[{"id":"x","title":"upgpkg: 5.3.20-1: update to latest version","message":"upgpkg: 5.3.20-1: update to latest version\n","author_name":"Tobias Powalowski","committed_date":"2026-09-15T21:51:33.000+02:00"}]"#;
        assert_eq!(read_arch(arch).unwrap(), [Commit { when: 1_789_501_893, author: "Tobias Powalowski".into(), text: "upgpkg: 5.3.20-1: update to latest version".into() }]);
        let cachy = r#"[{"sha":"y","commit":{"author":{"name":"Robin Candau","email":"r@example.org","date":"2026-12-02T09:37:34Z"},"message":"Cachy-Update: Update to v4.5.1 (#2205)"}}]"#;
        assert_eq!(read_cachyos(cachy).unwrap(), [Commit { when: 1_796_204_254, author: "Robin Candau".into(), text: "Cachy-Update: Update to v4.5.1 (#2205)".into() }]);
        assert!(read_arch(r#"{"message":"404 Project Not Found"}"#).is_err());
        assert!(arch_commits("libsigc++").contains("%2Flibsigcplusplus/"));
        assert!(arch_commits("gtk2+extra").contains("%2Fgtk2-extra/"));
        assert!(arch_commits("tree").contains("%2Funix-tree/"));
        assert!(cachyos_commits("libsigc++").contains("path=libsigc%2B%2B&"));
    }
}
