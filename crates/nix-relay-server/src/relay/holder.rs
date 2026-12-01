use nix_relay_protocol::{BuildId, ClientEvent, PushId, QueryId, RelayMessage, ShareId, StorePath};

use crate::scheduler::{Action, WorkerId};

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum Holder {
    Worker(WorkerId),
    Client(BuildId),
}

pub enum Notice {
    Query {
        query: QueryId,
        paths: Vec<StorePath>,
    },
    Share {
        share: ShareId,
        paths: Vec<StorePath>,
    },
    Missing {
        push: PushId,
        paths: Vec<StorePath>,
    },
    Pushed {
        push: PushId,
        error: Option<String>,
    },
}

impl Holder {
    pub fn tell(self, notice: Notice) -> Action {
        match self {
            Self::Worker(id) => Action::Worker(
                id,
                match notice {
                    Notice::Query { query, paths } => RelayMessage::Query { query, paths },
                    Notice::Share { share, paths } => RelayMessage::Share { share, paths },
                    Notice::Missing { push, paths } => RelayMessage::Missing { push, paths },
                    Notice::Pushed { push, error } => RelayMessage::Pushed { push, error },
                },
            ),
            Self::Client(build) => Action::Client(
                build,
                match notice {
                    Notice::Query { query, paths } => ClientEvent::Query { query, paths },
                    Notice::Share { share, paths } => ClientEvent::Share { share, paths },
                    Notice::Missing { push, paths } => ClientEvent::Missing { push, paths },
                    Notice::Pushed { push, error } => ClientEvent::Pushed { push, error },
                },
            ),
        }
    }
}
