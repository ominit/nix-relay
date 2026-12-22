use std::collections::HashMap;

use nix_relay_protocol::{PushId, Realised, RelayMessage, StorePath, UploadId};

use super::holder::{Holder, Notice};
use crate::scheduler::{Action, WorkerId};

#[cfg(test)]
mod tests;

struct Push {
    holder: Holder,
    push: PushId,
    cache_host: WorkerId,
}

pub struct Import {
    pub upload: UploadId,
    pub paths: Vec<StorePath>,
    pub realised: Vec<Realised>,
}

#[derive(Default)]
pub struct Pushes {
    pushes: HashMap<UploadId, Push>,
    uploads: HashMap<(Holder, PushId), UploadId>,
}

impl Pushes {
    pub fn start(
        &mut self,
        holder: Holder,
        push: PushId,
        cache_host: WorkerId,
        import: Import,
    ) -> Vec<Action> {
        let Import {
            upload,
            paths,
            realised,
        } = import;
        self.pushes.insert(
            upload,
            Push {
                holder,
                push,
                cache_host,
            },
        );
        self.uploads.insert((holder, push), upload);
        vec![Action::Worker(
            cache_host,
            RelayMessage::Import {
                upload,
                paths,
                realised,
            },
        )]
    }

    pub fn target(&self, holder: Holder, push: PushId) -> Option<(UploadId, WorkerId)> {
        let &upload = self.uploads.get(&(holder, push))?;
        Some((upload, self.pushes.get(&upload)?.cache_host))
    }

    pub fn active(&self, holder: Holder) -> Option<(UploadId, WorkerId)> {
        self.pushes
            .iter()
            .find(|(_, push)| push.holder == holder)
            .map(|(&upload, push)| (upload, push.cache_host))
    }

    pub fn done(&self, holder: Holder, push: PushId) -> Vec<Action> {
        self.target(holder, push)
            .map(|(upload, cache_host)| {
                vec![Action::Worker(
                    cache_host,
                    RelayMessage::UploadDone { upload },
                )]
            })
            .unwrap_or_default()
    }

    pub fn missing(&self, from: WorkerId, upload: UploadId, paths: Vec<StorePath>) -> Vec<Action> {
        match self.pushes.get(&upload) {
            Some(push) if push.cache_host == from => vec![push.holder.tell(Notice::Missing {
                push: push.push,
                paths,
            })],
            Some(_) | None => Vec::new(),
        }
    }

    pub fn imported(
        &mut self,
        from: WorkerId,
        upload: UploadId,
        error: Option<String>,
    ) -> Vec<Action> {
        match self.pushes.get(&upload) {
            Some(push) if push.cache_host == from => {}
            Some(_) | None => return Vec::new(),
        }
        let Some(push) = self.pushes.remove(&upload) else {
            return Vec::new();
        };
        self.uploads.remove(&(push.holder, push.push));
        vec![push.holder.tell(Notice::Pushed {
            push: push.push,
            error,
        })]
    }

    pub fn left(&mut self, gone: Holder) -> Vec<Action> {
        let mut actions = Vec::new();
        for (upload, push) in self
            .pushes
            .extract_if(|_, push| push.holder == gone || Holder::Worker(push.cache_host) == gone)
        {
            self.uploads.remove(&(push.holder, push.push));
            actions.push(if push.holder == gone {
                Action::Worker(push.cache_host, RelayMessage::UploadDone { upload })
            } else {
                push.holder.tell(Notice::Pushed {
                    push: push.push,
                    error: Some("the cache host disconnected during the push".to_owned()),
                })
            });
        }
        actions
    }
}
