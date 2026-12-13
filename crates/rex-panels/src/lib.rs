//! The host-management pages and windows of Olo Rex Client, for both
//! programs that show them.
//!
//! Host management is in Preferences ▸ Olo Rex Client (Ben, 2026-12-02:
//! "all the host management etc for olo rex client should have moved
//! under preferences too everything should be in there"), which is
//! another program than the one that holds the connections. None of
//! these pages or windows is drawn twice: the drawing is here, made
//! from records that the app keeps and says to Preferences as they are,
//! over its manage socket (`olo-rex-manage`: `host`, `server`,
//! `account`, `carry`, `repos`, `setup`, `move`). What a button asks
//! (`host_panel::HostDo`, `server_panel::ServerAsk`,
//! `account_panel::AccountDo`, `carry::CarryAsk`,
//! `repos_panel::ReposAsk`, `setup_panel::SetupAsk`,
//! `move_panel::MoveDo`) goes back the same way and is done by the app,
//! as its own windows' buttons were.
//!
//! - [`records`]: how a far host stands and what it has of Olo's, which
//!   host is shown and what is being done to it, a host's Rex server as
//!   root last found it.
//! - [`host_panel`], [`server_panel`]: a far host's whole page and its
//!   Rex server window.
//! - [`account`], [`account_panel`]: a far host's account setup window.
//! - [`carry`], [`carry_panel`]: this computer's agent settings compared
//!   against a far host's.
//! - [`repos_panel`]: the person's repositories and the add/edit form.
//! - [`setup`], [`setup_panel`]: Add Host and host setup steps.
//! - [`moving`], [`move_panel`]: moving an account to another host.
//! - [`parts`]: the lights, wells and command lines they are made of.
//!
//! A window that shows a page keeps its lists' rows ([`Holds`]): a list
//! draws its cells from its window's view as it is when they are wanted.

#[cfg(test)]
#[path = "../../../tools/dev/test_language.rs"]
mod test_language;

pub mod account;
pub mod account_panel;
pub mod carry;
pub mod carry_panel;
pub mod host_panel;
pub mod move_panel;
pub mod moving;
pub mod parts;
pub mod records;
pub mod repos_panel;
pub mod server_panel;
pub mod setup;
pub mod setup_panel;

/// What a window that shows these pages keeps for their lists (each
/// window, the lists of its own page: the others' are empty).
pub trait Holds: olo_kit::View {
    /// The Host page's screens ([`host_panel::screen_lines`]), as they
    /// were when the page was last drawn.
    fn host_screen_lines(&self) -> &[host_panel::ScreenLine] {
        &[]
    }
    /// The Server page's people ([`server_panel::person_rows`]).
    fn server_rows(&self) -> &[server_panel::PersonRow] {
        &[]
    }
    /// The Agent Settings window's lists ([`carry_panel::change_rows`],
    /// [`carry_panel::remembered_rows`]).
    fn carry_changes_rows(&self) -> &[carry_panel::ChangeRow] {
        &[]
    }
    fn carry_rem_rows(&self) -> &[carry_panel::RememberedRow] {
        &[]
    }
    /// The Repositories window's list ([`repos_panel::rows`]).
    fn repos_rows(&self) -> &[repos_panel::RepoRow] {
        &[]
    }
}
