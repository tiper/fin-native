//! SyncPlay's requests ([`super::super::syncplay`] says what each one is and reads the answers).

use super::*;
use crate::jellyfin::syncplay::{answer, Answer as Said, Request};

impl JfClient {
    /// Run `request` against this server. Blocks.
    pub fn syncplay(&self, request: &Request) -> Said {
        let (verb, path) = request.verb_path();
        let reply = self.send(verb, &path, request.body().as_deref());
        answer(request, reply.as_ref().map(|r| r.status), reply.as_ref().map_or(&[], |r| &r.body))
    }
}
