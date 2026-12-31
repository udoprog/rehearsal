//! Chains of WebDriver input actions, as everything here performs them.
//!
//! `thirtyfour`'s own chains take 250 ms over every move of the pointer.

use std::sync::Arc;
use std::time::Duration;

use thirtyfour::action_chain::ActionChain;
use thirtyfour::session::handle::SessionHandle;

/// How long each step of a drag takes: a frame at 60 Hz, and a little over.
///
/// A page that begins to listen for moves as it renders the press does so in
/// the next frame. Firefox performs steps of no time within that frame, so
/// such a page would hear nothing of the drag. Chrome sends a step as its time
/// begins rather than as it ends, so there it is the second step such a page
/// hears first, however long they take.
const DRAG_STEP: Duration = Duration::from_millis(20);

/// Begin a chain whose moves take no time.
pub(crate) fn actions(handle: &Arc<SessionHandle>) -> ActionChain {
    ActionChain::new_with_delay(handle.clone(), None, Some(Duration::ZERO))
}

/// Begin a chain that presses and carries, each move taking [`DRAG_STEP`].
///
/// The press belongs in the same chain as the moves: Chrome starts no drag of
/// its own for moves performed apart from the press before them.
pub(crate) fn drag_actions(handle: &Arc<SessionHandle>) -> ActionChain {
    ActionChain::new_with_delay(handle.clone(), None, Some(DRAG_STEP))
}
