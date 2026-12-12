//! Arch's security tracker (security.archlinux.org): its groups of
//! issues, each the packages it is in, the version that fixes it and the
//! CVEs it is ([`FEED`], one JSON list). An update fixes a group when the
//! group names the package, the installed version is older than the fix
//! and the update's is the fix or newer: CachyOS's rebuilds of Arch's
//! packages (`2.4.72-1.1` for `2.4.72-1`) compare as newer, as pacman
//! compares them.

use serde::Deserialize;

use crate::vercmp;

/// Every group the tracker knows, as JSON.
pub const FEED: &str = "https://security.archlinux.org/issues/all.json";

/// A group of issues ("AVG-2843").
#[derive(Debug, Clone, Default, PartialEq, Deserialize)]
#[serde(default)]
pub struct Group {
    pub name: String,
    pub packages: Vec<String>,
    /// "Vulnerable", "Fixed", "Not affected", "Unknown".
    pub status: String,
    /// "Critical", "High", "Medium", "Low", "Unknown".
    pub severity: String,
    /// What it lets happen: "arbitrary code execution".
    #[serde(rename = "type")]
    pub kind: String,
    pub affected: String,
    /// The version that fixes it, where one does.
    pub fixed: Option<String>,
    /// Its CVEs.
    pub issues: Vec<String>,
    /// Arch's advisories of it ("ASA-202301-12").
    pub advisories: Vec<String>,
}

/// The tracker's feed read; an error says why it can't be.
pub fn parse(json: &str) -> Result<Vec<Group>, String> {
    serde_json::from_str(json).map_err(|e| e.to_string())
}

/// The groups updating `name` from `installed` to `new` fixes.
pub fn fixed_by<'a>(groups: &'a [Group], name: &str, installed: &str, new: &str) -> Vec<&'a Group> {
    groups.iter().filter(|g| g.packages.iter().any(|p| p == name)).filter(|g| g.fixed.as_deref().is_some_and(|f| vercmp(installed, f).is_lt() && vercmp(new, f).is_ge())).collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    /// An update fixes what it reaches past: not a fix older than what's
    /// installed, not one newer than the update, not another package's;
    /// a CachyOS rebuild of the fixed version counts; a group with no
    /// fix never does.
    #[test]
    fn an_update_fixes_what_it_reaches() {
        let feed = r#"[
            {"name":"AVG-1","packages":["apache"],"status":"Fixed","severity":"High","type":"denial of service","affected":"2.4.71-1","fixed":"2.4.72-1","ticket":null,"issues":["CVE-2026-1"],"advisories":[]},
            {"name":"AVG-2","packages":["apache"],"status":"Fixed","severity":"Low","type":"information disclosure","affected":"2.4.60-1","fixed":"2.4.61-1","issues":[],"advisories":[]},
            {"name":"AVG-3","packages":["apache"],"status":"Fixed","severity":"Critical","type":"arbitrary code execution","affected":"2.4.72-1","fixed":"2.4.73-1","issues":[],"advisories":[]},
            {"name":"AVG-4","packages":["apache","nginx"],"status":"Vulnerable","severity":"Medium","type":"unknown","affected":"2.4.71-1","fixed":null,"issues":[],"advisories":[]},
            {"name":"AVG-5","packages":["bluedevil"],"status":"Fixed","severity":"Medium","type":"unknown","affected":"1:6.8.3-1","fixed":"1:6.8.4-1","issues":[],"advisories":[]}
        ]"#;
        let groups = parse(feed).unwrap();
        let names = |v: Vec<&Group>| v.into_iter().map(|g| g.name.clone()).collect::<Vec<_>>();
        assert_eq!(names(fixed_by(&groups, "apache", "2.4.71-1.1", "2.4.72-1.1")), ["AVG-1"]);
        assert_eq!(names(fixed_by(&groups, "apache", "2.4.72-1", "2.4.73-2")), ["AVG-3"]);
        assert_eq!(names(fixed_by(&groups, "nginx", "1.0-1", "2.0-1")), Vec::<String>::new());
        assert_eq!(names(fixed_by(&groups, "bluedevil", "1:6.8.3-1.1", "1:6.8.4-1.1")), ["AVG-5"]);
        assert!(parse("<html>").is_err());
    }
}
