//! Turns bound key down/up events into tap / hold / double-tap macro runs.
//!
//! Simple bindings (tap only) fire immediately on key-down. Gesture bindings fire:
//! - hold:   once the key has been held for `hold_time`
//! - double: on the second press within `double_time` of the first release
//! - tap:    on release (or, if a double is bound, once `double_time` passes without one)

use std::collections::HashMap;
use std::sync::mpsc::{self, Receiver, RecvTimeoutError, Sender};
use std::sync::Arc;
use std::thread;
use std::time::Instant;

use crate::bindings::{Binding, Input};
use crate::input::Event;
use crate::macros::{self, Macro, Runtime};

type Cell = (usize, usize);

pub enum GestureEvent {
    Down { input: Input, binding: Arc<Binding>, runtime: Arc<Runtime>, cell: Option<Cell> },
    Up { input: Input },
}

struct KeyState {
    binding: Arc<Binding>,
    runtime: Arc<Runtime>,
    cell: Option<Cell>,
    down_at: Instant,
    held: bool,
    /// hold/double already fired for this press: ignore the release
    consumed: bool,
    /// released once; waiting to see if a second press follows
    released_at: Option<Instant>,
}

/// Decisions are separated from execution so the state machine can be unit-tested.
#[derive(Debug, PartialEq, Eq)]
enum Fire {
    Tap,
    Hold,
    Double,
}

struct Machine {
    keys: HashMap<Input, KeyState>,
}

impl Machine {
    fn down(&mut self, now: Instant, input: Input, binding: Arc<Binding>, runtime: Arc<Runtime>, cell: Option<Cell>) -> Vec<(Fire, KeyState)> {
        let wheel = matches!(input, Input::WheelUp | Input::WheelDown);
        if binding.is_simple() || wheel {
            let st = KeyState { binding, runtime, cell, down_at: now, held: false, consumed: true, released_at: None };
            return vec![(Fire::Tap, st)];
        }
        if let Some(st) = self.keys.get_mut(&input) {
            if let Some(rel) = st.released_at {
                if st.binding.double.is_some() && now.duration_since(rel) <= st.binding.double_time {
                    let st = self.keys.remove(&input).unwrap();
                    // Remember the press so its release is swallowed.
                    self.keys.insert(input, KeyState { consumed: true, released_at: None, held: true, ..clone_state(&st, now) });
                    return vec![(Fire::Double, st)];
                }
            }
        }
        // A pending tap from an earlier press that timed out is flushed by tick().
        let mut fired = Vec::new();
        if let Some(old) = self.keys.remove(&input) {
            if old.released_at.is_some() && !old.consumed {
                fired.push((Fire::Tap, old));
            }
        }
        self.keys.insert(input, KeyState { binding, runtime, cell, down_at: now, held: true, consumed: false, released_at: None });
        fired
    }

    fn up(&mut self, now: Instant, input: Input) -> Vec<(Fire, KeyState)> {
        let Some(st) = self.keys.get_mut(&input) else { return vec![] };
        st.held = false;
        if st.consumed {
            self.keys.remove(&input);
            return vec![];
        }
        if st.binding.double.is_some() {
            st.released_at = Some(now);
            return vec![];
        }
        let st = self.keys.remove(&input).unwrap();
        if st.binding.tap.is_some() { vec![(Fire::Tap, st)] } else { vec![] }
    }

    /// Fire timed-out holds and taps; returns the next deadline, if any.
    fn tick(&mut self, now: Instant) -> (Vec<(Fire, KeyState)>, Option<Instant>) {
        let mut fired = Vec::new();
        let mut next: Option<Instant> = None;
        let mut done = Vec::new();
        for (input, st) in self.keys.iter_mut() {
            if st.held && !st.consumed && st.binding.hold.is_some() {
                let at = st.down_at + st.binding.hold_time;
                if now >= at {
                    st.consumed = true;
                    fired.push((Fire::Hold, clone_state(st, now)));
                } else {
                    next = Some(next.map_or(at, |n| n.min(at)));
                }
            }
            if let Some(rel) = st.released_at {
                let at = rel + st.binding.double_time;
                if now >= at {
                    done.push(*input);
                } else {
                    next = Some(next.map_or(at, |n| n.min(at)));
                }
            }
        }
        for input in done {
            let st = self.keys.remove(&input).unwrap();
            if st.binding.tap.is_some() {
                fired.push((Fire::Tap, st));
            }
        }
        (fired, next)
    }
}

fn clone_state(st: &KeyState, now: Instant) -> KeyState {
    KeyState {
        binding: st.binding.clone(),
        runtime: st.runtime.clone(),
        cell: st.cell,
        down_at: now,
        held: st.held,
        consumed: st.consumed,
        released_at: st.released_at,
    }
}

fn execute(fire: Fire, st: KeyState, tx: &Sender<Event>) {
    let mac: Option<&Arc<Macro>> = match fire {
        Fire::Tap => st.binding.tap.as_ref(),
        Fire::Hold => st.binding.hold.as_ref(),
        Fire::Double => st.binding.double.as_ref(),
    };
    if let Some(m) = mac {
        let feedback = st.binding.feedback.unwrap_or(m.feedback);
        macros::spawn(m.clone(), st.runtime.clone(), st.cell, feedback, st.binding.mods, tx.clone());
    }
}

/// Start the gesture thread; send it GestureEvents.
pub fn start(tx: Sender<Event>) -> Sender<GestureEvent> {
    let (gtx, grx) = mpsc::channel();
    thread::Builder::new().name("gestures".into()).spawn(move || run(grx, tx)).expect("spawn gesture thread");
    gtx
}

fn run(rx: Receiver<GestureEvent>, tx: Sender<Event>) {
    let mut m = Machine { keys: HashMap::new() };
    let mut deadline: Option<Instant> = None;
    loop {
        let ev = match deadline {
            Some(d) => match rx.recv_timeout(d.saturating_duration_since(Instant::now())) {
                Ok(ev) => Some(ev),
                Err(RecvTimeoutError::Timeout) => None,
                Err(RecvTimeoutError::Disconnected) => return,
            },
            None => match rx.recv() {
                Ok(ev) => Some(ev),
                Err(_) => return,
            },
        };
        let now = Instant::now();
        let fired = match ev {
            Some(GestureEvent::Down { input, binding, runtime, cell }) => m.down(now, input, binding, runtime, cell),
            Some(GestureEvent::Up { input }) => m.up(now, input),
            None => vec![],
        };
        for (f, st) in fired {
            execute(f, st, &tx);
        }
        let (fired, next) = m.tick(Instant::now());
        for (f, st) in fired {
            execute(f, st, &tx);
        }
        deadline = next;
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::config::Shells;
    use std::time::Duration;

    fn binding(hold: bool, double: bool) -> Arc<Binding> {
        let m = || Some(Arc::new(Macro { name: "m".into(), steps: vec![], feedback: false }));
        Arc::new(Binding {
            tap: m(),
            hold: if hold { m() } else { None },
            double: if double { m() } else { None },
            hold_time: Duration::from_millis(300),
            double_time: Duration::from_millis(200),
            feedback: None,
            color: None,
            mods: 0,
        })
    }

    fn rt() -> Arc<Runtime> {
        Arc::new(Runtime { macros: HashMap::new(), env: HashMap::new(), shells: Shells::default() })
    }

    fn kinds(v: Vec<(Fire, KeyState)>) -> Vec<Fire> {
        v.into_iter().map(|(f, _)| f).collect()
    }

    const K: Input = Input::Special(0x20);
    const MS: fn(u64) -> Duration = Duration::from_millis;

    #[test]
    fn simple_fires_on_down() {
        let mut m = Machine { keys: HashMap::new() };
        let t = Instant::now();
        assert_eq!(kinds(m.down(t, K, binding(false, false), rt(), None)), vec![Fire::Tap]);
        assert!(m.up(t + MS(50), K).is_empty());
    }

    #[test]
    fn tap_vs_hold() {
        let mut m = Machine { keys: HashMap::new() };
        let t = Instant::now();
        assert!(m.down(t, K, binding(true, false), rt(), None).is_empty());
        assert_eq!(kinds(m.up(t + MS(100), K)), vec![Fire::Tap]);

        assert!(m.down(t + MS(1000), K, binding(true, false), rt(), None).is_empty());
        let (f, next) = m.tick(t + MS(1100));
        assert!(f.is_empty());
        assert_eq!(next, Some(t + MS(1300)));
        assert_eq!(kinds(m.tick(t + MS(1300)).0), vec![Fire::Hold]);
        assert!(m.up(t + MS(1500), K).is_empty()); // no tap after a hold
    }

    #[test]
    fn double_tap() {
        let mut m = Machine { keys: HashMap::new() };
        let t = Instant::now();
        let b = binding(false, true);
        assert!(m.down(t, K, b.clone(), rt(), None).is_empty());
        assert!(m.up(t + MS(50), K).is_empty());
        assert_eq!(kinds(m.down(t + MS(150), K, b.clone(), rt(), None)), vec![Fire::Double]);
        assert!(m.up(t + MS(200), K).is_empty());
        assert!(m.tick(t + MS(1000)).0.is_empty());

        // single tap fires once the double window passes
        assert!(m.down(t + MS(2000), K, b.clone(), rt(), None).is_empty());
        assert!(m.up(t + MS(2050), K).is_empty());
        assert!(m.tick(t + MS(2100)).0.is_empty());
        assert_eq!(kinds(m.tick(t + MS(2250)).0), vec![Fire::Tap]);
    }
}
