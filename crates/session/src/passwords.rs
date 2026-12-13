//! Only the session knows which two children to put in touch. Keep a
//! control connection to each so either can be replaced independently.
use std::{
    io,
    process::{Child, Command},
};

use olo_protocol::passwords_link::Link;

#[derive(Default)]
pub(super) struct Links {
    server: Option<Link>,
    passwords: Option<Link>,
    connection: u64,
}

impl Links {
    pub fn start(&mut self, name: &str, mut cmd: Command) -> io::Result<Child> {
        let end = match name {
            "olo-app-server" => &mut self.server,
            "olo-passwords" => &mut self.passwords,
            _ => return cmd.spawn(),
        };
        *end = None;
        let (child, link) = Link::spawn(cmd)?;
        *end = Some(link);
        if let (Some(server), Some(passwords)) = (&self.server, &self.passwords) {
            self.connection += 1;
            if let Err(e) = Link::introduce(server, passwords, self.connection) {
                super::log(format!("could not connect Passwords to app_server: {e}"));
            }
        }
        Ok(child)
    }
}
