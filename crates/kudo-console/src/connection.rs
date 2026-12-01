//! The page's live connection: what counts as alive, when to retry, and what
//! the top bar says.
//!
//! implements: 1915546ff9a9c5d37b444c880e04ceb50ef92a8d5e6b018a086a871c79560c6e@3562cfa8de559d6d7780429d903d52034be66082504d3e7e68120ff09bd272c9
//! implements: 5392d00d71b2d61f1888b14860ea16287e700851eb0f22a57e8cbf6b163b1d1c@5392d00d71b2d61f1888b14860ea16287e700851eb0f22a57e8cbf6b163b1d1c

use std::time::Duration;

/// How long the server holds one long-poll.
pub const POLL_HOLD: Duration = Duration::from_secs(5);

/// How long the page waits for an answer before it treats the request as dead.
pub const DEADLINE: Duration = Duration::from_secs(15);

/// The first retry delay, doubled per attempt.
pub const BACKOFF_MIN: Duration = Duration::from_millis(500);

/// The retry delay's ceiling.
pub const BACKOFF_MAX: Duration = Duration::from_secs(30);

fn millis(value: Duration) -> u64 {
    u64::try_from(value.as_millis()).unwrap_or(u64::MAX)
}

/// How long ago, in words: `12s`, `3m`, `2h`.
pub fn age_label(age: Duration) -> String {
    let seconds = age.as_secs();
    if seconds < 60 {
        format!("{seconds}s")
    } else if seconds < 3_600 {
        format!("{}m", seconds / 60)
    } else {
        format!("{}h", seconds / 3_600)
    }
}

/// Why a wake happened.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Wake {
    /// The page became visible again.
    Visible,
    /// The window gained focus.
    Focus,
    /// The page was shown, including from the back/forward cache.
    PageShow,
    /// The network came back.
    Online,
    /// The network went away.
    Offline,
}

/// What the top bar says.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum LinkState {
    /// A resumed page is probing; nothing has succeeded yet.
    Checking,
    /// A read completed recently.
    Live,
    /// A read failed or timed out; retrying.
    Reconnecting,
    /// The browser says the network is away.
    Offline,
}

impl LinkState {
    /// The value the stylesheet names.
    pub fn attr(self) -> &'static str {
        match self {
            LinkState::Checking => "checking",
            LinkState::Live => "live",
            LinkState::Reconnecting => "reconnecting",
            LinkState::Offline => "offline",
        }
    }
}

/// What the page hands the top bar: state plus how long since the last read.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct ConnectionView {
    pub state: LinkState,
    pub age: Duration,
    pub attempts: u32,
}

impl Default for ConnectionView {
    fn default() -> Self {
        Self {
            state: LinkState::Checking,
            age: Duration::ZERO,
            attempts: 0,
        }
    }
}

/// The policy: one in-flight request at a time, a deadline, backoff, and the
/// last completed read as the only evidence of a live connection.
#[derive(Clone, Debug)]
pub struct Connection {
    state: LinkState,
    last_ok_ms: Option<u64>,
    started_ms: u64,
    in_flight_since: Option<u64>,
    attempts: u32,
    backoff: Duration,
    offline: bool,
}

impl Connection {
    /// A page that has not completed a read yet.
    pub fn new(now_ms: u64) -> Self {
        Self {
            state: LinkState::Checking,
            last_ok_ms: None,
            started_ms: now_ms,
            in_flight_since: None,
            attempts: 0,
            backoff: BACKOFF_MIN,
            offline: false,
        }
    }

    /// A request is now in flight.
    pub fn begin(&mut self, now_ms: u64) {
        self.in_flight_since = Some(now_ms);
    }

    /// A read completed; whether the page now has to resync (it was not live).
    pub fn succeeded(&mut self, now_ms: u64) -> bool {
        let was_live = self.state == LinkState::Live;
        self.state = LinkState::Live;
        self.last_ok_ms = Some(now_ms);
        self.in_flight_since = None;
        self.attempts = 0;
        self.backoff = BACKOFF_MIN;
        !was_live
    }

    /// A read failed; how long to wait before the next one.
    pub fn failed(&mut self, _now_ms: u64) -> Duration {
        self.in_flight_since = None;
        self.attempts = self.attempts.saturating_add(1);
        self.backoff = self.next_backoff();
        self.state = if self.offline {
            LinkState::Offline
        } else {
            LinkState::Reconnecting
        };
        self.backoff
    }

    /// The in-flight request is past its deadline; whether it was declared dead.
    pub fn timed_out(&mut self, now_ms: u64) -> bool {
        let Some(start) = self.in_flight_since else {
            return false;
        };
        if now_ms.saturating_sub(start) < millis(DEADLINE) {
            return false;
        }
        self.failed(now_ms);
        true
    }

    /// The page woke (or came online); whether to probe now.
    pub fn woke(&mut self, _now_ms: u64) -> bool {
        self.in_flight_since = None;
        self.attempts = 0;
        self.backoff = BACKOFF_MIN;
        self.state = if self.offline {
            LinkState::Offline
        } else {
            LinkState::Checking
        };
        !self.offline
    }

    /// The browser says the network is away.
    pub fn went_offline(&mut self) {
        self.offline = true;
        self.state = LinkState::Offline;
        self.in_flight_since = None;
    }

    /// The browser says the network is back.
    pub fn came_online(&mut self, _now_ms: u64) {
        self.offline = false;
        self.state = LinkState::Checking;
        self.in_flight_since = None;
        self.attempts = 0;
        self.backoff = BACKOFF_MIN;
    }

    /// Whether the network is away.
    pub fn is_offline(&self) -> bool {
        self.offline
    }

    /// What the top bar says now.
    pub fn state(&self) -> LinkState {
        self.state
    }

    /// The delay before the next retry.
    pub fn backoff(&self) -> Duration {
        self.backoff
    }

    /// The delay before the next retry, jittered down by up to 20% by `random`.
    pub fn jittered_backoff(&self, random: u32) -> Duration {
        let base = millis(self.backoff);
        let span = base / 5;
        let bump = if span == 0 {
            0
        } else {
            u64::from(random) % (span + 1)
        };
        Duration::from_millis(base.saturating_sub(bump))
    }

    /// How long the in-flight request has left, if one is in flight.
    pub fn deadline_left(&self, now_ms: u64) -> Option<Duration> {
        let start = self.in_flight_since?;
        Some(DEADLINE.saturating_sub(Duration::from_millis(now_ms.saturating_sub(start))))
    }

    /// The next base delay after an attempt.
    fn next_backoff(&self) -> Duration {
        let doublings = self.attempts.saturating_sub(1).min(6);
        let factor = 1u64 << doublings;
        Duration::from_millis(
            millis(BACKOFF_MIN)
                .saturating_mul(factor)
                .min(millis(BACKOFF_MAX)),
        )
    }

    /// What the top bar draws at `now_ms`.
    pub fn view(&self, now_ms: u64) -> ConnectionView {
        let since = self.last_ok_ms.unwrap_or(self.started_ms);
        ConnectionView {
            state: self.state,
            age: Duration::from_millis(now_ms.saturating_sub(since)),
            attempts: self.attempts,
        }
    }
}

#[cfg(test)]
mod tests {
    #![allow(clippy::unwrap_used, clippy::expect_used, reason = "tests")]

    use super::*;

    fn ms(value: Duration) -> u64 {
        u64::try_from(value.as_millis()).unwrap()
    }

    #[test]
    fn the_beat_is_five_seconds_and_the_deadline_fifteen() {
        assert_eq!(POLL_HOLD, Duration::from_secs(5));
        assert_eq!(DEADLINE, Duration::from_secs(15));
        assert!(DEADLINE > POLL_HOLD, "the page outlives one server hold");
    }

    #[test]
    fn a_new_page_is_checking() {
        let connection = Connection::new(1_000);
        assert_eq!(connection.state(), LinkState::Checking);
        let view = connection.view(6_000);
        assert_eq!(view.state, LinkState::Checking);
        assert_eq!(ms(view.age), 5_000);
    }

    #[test]
    fn a_poll_past_the_deadline_is_dead() {
        let mut connection = Connection::new(0);
        connection.begin(1_000);
        assert!(!connection.timed_out(1_000 + ms(DEADLINE) - 1));
        assert!(connection.timed_out(1_000 + ms(DEADLINE)));
        assert_eq!(connection.state(), LinkState::Reconnecting);
    }

    #[test]
    fn backoff_doubles_and_caps() {
        let mut connection = Connection::new(0);
        let waits: Vec<u64> = (0..8).map(|_| ms(connection.failed(0))).collect();
        assert_eq!(
            waits,
            [500, 1_000, 2_000, 4_000, 8_000, 16_000, 30_000, 30_000]
        );
    }

    #[test]
    fn success_is_the_only_liveness() {
        let mut connection = Connection::new(0);
        connection.begin(0);
        assert!(connection.succeeded(1_000), "the first success resyncs");
        assert_eq!(connection.state(), LinkState::Live);
        assert_eq!(connection.backoff(), BACKOFF_MIN);
        connection.begin(1_000);
        assert!(
            !connection.succeeded(2_000),
            "a live success needs no resync"
        );
    }

    #[test]
    fn a_gap_resyncs() {
        let mut connection = Connection::new(0);
        connection.begin(0);
        assert!(connection.succeeded(1_000));
        connection.begin(1_000);
        connection.failed(2_000);
        connection.begin(2_500);
        assert!(connection.succeeded(3_000), "a reconnect resyncs");
    }

    #[test]
    fn waking_resets_backoff_and_probes() {
        let mut connection = Connection::new(0);
        connection.failed(0);
        connection.failed(0);
        assert_eq!(connection.backoff(), Duration::from_secs(1));
        assert!(connection.woke(0));
        assert_eq!(connection.state(), LinkState::Checking);
        assert_eq!(connection.backoff(), BACKOFF_MIN);
    }

    #[test]
    fn offline_waits_for_online() {
        let mut connection = Connection::new(0);
        connection.went_offline();
        assert_eq!(connection.state(), LinkState::Offline);
        assert!(!connection.woke(0), "no probe while offline");
        connection.came_online(0);
        assert_eq!(connection.state(), LinkState::Checking);
        assert!(connection.woke(0));
    }

    #[test]
    fn jitter_stays_bounded() {
        let mut connection = Connection::new(0);
        connection.failed(0);
        let backoff = connection.backoff();
        for random in [0, 1, 7, u32::MAX] {
            let jittered = connection.jittered_backoff(random);
            assert!(
                jittered >= backoff - backoff / 5,
                "{jittered:?} below 20% under {backoff:?}"
            );
            assert!(jittered <= backoff, "{jittered:?} above {backoff:?}");
        }
    }

    #[test]
    fn jitter_still_applies_at_the_cap() {
        let mut connection = Connection::new(0);
        for _ in 0..8 {
            connection.failed(0);
        }
        assert_eq!(connection.backoff(), BACKOFF_MAX);
        let full = connection.jittered_backoff(0);
        let least = connection.jittered_backoff(u32::MAX);
        assert_eq!(full, BACKOFF_MAX);
        assert!(least >= BACKOFF_MAX - BACKOFF_MAX / 5);
        assert!(least < full, "the cap still decorrelates clients");
    }

    #[test]
    fn failing_while_offline_stays_offline() {
        let mut connection = Connection::new(0);
        connection.went_offline();
        connection.failed(0);
        assert_eq!(connection.state(), LinkState::Offline);
    }

    #[test]
    fn nothing_in_flight_cannot_time_out() {
        let mut connection = Connection::new(0);
        assert!(!connection.timed_out(100_000));
        assert_eq!(connection.state(), LinkState::Checking);
    }

    #[test]
    fn the_deadline_counts_from_the_request() {
        let mut connection = Connection::new(0);
        assert_eq!(connection.deadline_left(0), None);
        connection.begin(1_000);
        assert_eq!(connection.deadline_left(1_000), Some(DEADLINE));
        assert_eq!(
            connection.deadline_left(1_000 + ms(DEADLINE) - 1),
            Some(Duration::from_millis(1))
        );
    }

    #[test]
    fn the_view_reports_the_last_success() {
        let mut connection = Connection::new(1_000);
        connection.begin(1_000);
        connection.succeeded(2_000);
        let view = connection.view(5_000);
        assert_eq!(view.state, LinkState::Live);
        assert_eq!(ms(view.age), 3_000);
    }

    #[test]
    fn an_age_reads_in_seconds_minutes_hours() {
        assert_eq!(age_label(Duration::from_secs(12)), "12s");
        assert_eq!(age_label(Duration::from_secs(180)), "3m");
        assert_eq!(age_label(Duration::from_secs(2 * 3_600 + 60)), "2h");
    }
}
