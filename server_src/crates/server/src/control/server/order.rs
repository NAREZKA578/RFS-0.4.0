use crate::config::VoteKickConfig;

/// The stage-2 orders the door queues for the tick loop (А.2 item 1). The
/// loop drains them at the start of a tick — the same "commands execute
/// between ticks" order section 6.3 fixes for player commands. The door
/// gates against its snapshot; the loop is the only mutator and re-checks
/// its live state, so a snapshot-raced duplicate (`stop` twice) resolves
/// idempotently there.
#[derive(Debug, Clone, PartialEq)]
pub enum ControlOrder {
    /// `say`: the text was gated at the door; the loop fans it out as one
    /// `GameEvent::Announcement` per connection-boundary rule.
    Say { text: String },
    /// `kick`: the loop delivers the reason event first, then
    /// `Disconnect(Kicked)` — the order leaves the socket in enqueue order
    /// (the delivery itself is best effort, №272: events ride the
    /// unreliable channel).
    Kick { connection_id: u32, reason: String },
    /// `stop`: `0` — immediate; N — the soft-stop, 60/30/10 s announcements,
    /// a stop on an empty server runs immediately whatever the delay.
    Stop { delay_s: u64 },
    /// `reload`'s live-applyable difference: the door validated the whole
    /// file and answered; the loop adopts the section between ticks and
    /// may keep a standing vote's tally.
    ReloadVoteKick { vote_kick: VoteKickConfig },
    /// `ban` (stage 3): the door writes the ban to the list file and queues
    /// the order so the loop disconnects the target between ticks.
    Ban { target: String, reason: String },
    /// `unban` (stage 3): the door removes the entry from the list file and
    /// queues the order for the journal.
    Unban { target: String },
    /// `end_match` (stage 4): the loop moves the match to `ending`, then
    /// disconnects everyone with `MatchEnded` (the clients may reconnect
    /// into the fresh match the same order builds).
    EndMatch,
    /// `start_match` (stage 4): the loop moves the match to `in_progress`.
    StartMatch,
    /// `restart_match` (stage 4): the loop resets the match to `waiting`.
    RestartMatch,
}

/// How many orders may wait between ticks. The door pushes at most
/// `commands_per_second` per connection, the loop drains once per tick —
/// a full one means the loop has not ticked for that long, which is the
/// operator's real story. №755: 256 — seconds of storm headroom and a
/// margin over the old 64 without changing the drain loop.
pub const QUEUE_CAP: usize = 256;

impl ControlOrder {
    /// The journal's `command` field for whatever the loop does with this
    /// order — including ignoring one when a stop is already in the air: a
    /// snapshot-raced duplicate is real history too.
    pub fn journal_line(&self) -> String {
        match self {
            ControlOrder::Say { text } => format!("say {text:?}"),
            ControlOrder::Kick {
                connection_id,
                reason,
            } => format!("kick {connection_id} {reason:?}"),
            ControlOrder::Stop { delay_s } => format!("stop {delay_s}"),
            ControlOrder::ReloadVoteKick { .. } => "reload (vote_kick)".into(),
            ControlOrder::Ban { target, reason } => {
                format!("ban {target} {reason:?}")
            }
            ControlOrder::Unban { target } => format!("unban {target}"),
            ControlOrder::EndMatch => "end_match".into(),
            ControlOrder::StartMatch => "start_match".into(),
            ControlOrder::RestartMatch => "restart_match".into(),
        }
    }
}
