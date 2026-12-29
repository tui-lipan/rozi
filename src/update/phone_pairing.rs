use std::sync::Arc;

use tui_lipan::prelude::*;

use crate::AppRoot;
use crate::ops::phone_pairing;
use crate::pairing::{End, Open};

#[derive(Clone)]
pub enum Msg {
    Close,
    CopyLink,
    /// Make a new code after one that nobody answered.
    Again,
    /// The rest is about the code of one attempt.
    Of(u64, Progress),
}

#[derive(Clone)]
pub enum Progress {
    Opened(Arc<Open>),
    /// Another second went by.
    Waiting,
    Ended(End),
    /// The dialog said long enough that it worked.
    Settled,
}

pub(crate) fn handle(ctx: &mut Context<AppRoot>, msg: Msg) -> Update {
    match msg {
        Msg::Close => phone_pairing::close(ctx),
        Msg::CopyLink => phone_pairing::copy_link(ctx),
        Msg::Again => phone_pairing::start(ctx),
        Msg::Of(attempt, progress) => phone_pairing::progress(ctx, attempt, progress),
    }
}
