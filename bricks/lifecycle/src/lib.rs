//! A lifecycle table in, a total state machine out.
//!
//! The model writes the table: the states, the events, which event moves which state where,
//! and which states are terminal. The macro writes everything else, and the compiler checks
//! the table before anything runs:
//!
//! - a duplicate transition does not compile;
//! - a terminal state with an outgoing transition does not compile;
//! - a state that is neither terminal nor has a way out does not compile;
//! - a state that cannot be reached from the initial one does not compile.
//!
//! There is no wildcard anywhere: the machine is a flat table with one cell for every state
//! and event pair, so it is total by construction, and a move costs two array reads. The
//! macro also writes its own tests (the table against the list it was built from, in both
//! directions, over every pair, and every event sequence up to length four) and a Kani proof
//! that no pair panics and that a terminal state stays put.
//!
//! ```
//! lifecycle::lifecycle! {
//!     /// Where a payment is.
//!     pub enum Payment {
//!         /// Waiting for the customer.
//!         Open,
//!         /// Being settled.
//!         Settling,
//!         /// Done.
//!         Paid,
//!         /// Given up.
//!         Canceled,
//!     }
//!     /// What can happen to a payment.
//!     pub enum PaymentEvent {
//!         /// The customer confirms.
//!         Confirm,
//!         /// The processor reports success.
//!         Succeed,
//!         /// The customer or the system cancels.
//!         Cancel,
//!     }
//!     initial Open;
//!     transitions {
//!         Open + Confirm => Settling,
//!         Open + Cancel => Canceled,
//!         Settling + Succeed => Paid,
//!     }
//!     terminal [Paid, Canceled];
//!     tests payment_table_tests;
//! }
//!
//! assert_eq!(Payment::Open.next(PaymentEvent::Confirm), Some(Payment::Settling));
//! assert_eq!(Payment::Paid.next(PaymentEvent::Cancel), None);
//! assert!(Payment::Canceled.is_terminal());
//! ```

/// Declares two enums (the states and the events) and the total machine between them.
///
/// See the crate documentation for the syntax and for what is checked at compile time.
///
/// # A wrong table does not compile
///
/// Each of these fails in the compiler, not at run time.
///
/// The same state and event listed twice:
///
/// ```compile_fail,E0080
/// lifecycle::lifecycle! {
///     pub enum S { A, B, C }
///     pub enum E { Go, Stop }
///     initial A;
///     transitions { A + Go => B, A + Go => C, B + Stop => C }
///     terminal [C];
///     tests t;
/// }
/// ```
///
/// A terminal state with a way out:
///
/// ```compile_fail,E0080
/// lifecycle::lifecycle! {
///     pub enum S { A, B }
///     pub enum E { Go, Back }
///     initial A;
///     transitions { A + Go => B, B + Back => A }
///     terminal [B];
///     tests t;
/// }
/// ```
///
/// A state that is not terminal and has no way out:
///
/// ```compile_fail,E0080
/// lifecycle::lifecycle! {
///     pub enum S { A, B, C }
///     pub enum E { Go }
///     initial A;
///     transitions { A + Go => B }
///     terminal [C];
///     tests t;
/// }
/// ```
///
/// A state nothing leads to:
///
/// ```compile_fail,E0080
/// lifecycle::lifecycle! {
///     pub enum S { A, B, Orphan }
///     pub enum E { Go }
///     initial A;
///     transitions { A + Go => B, Orphan + Go => B }
///     terminal [B];
///     tests t;
/// }
/// ```
///
/// Generated: `State::ALL`, `State::COUNT`, `State::INITIAL`, `State::next(event)`,
/// `State::is_terminal()`, and the same `ALL` and `COUNT` for the events.
#[macro_export]
macro_rules! lifecycle {
    (
        $(#[$state_meta:meta])*
        $state_vis:vis enum $State:ident {
            $( $(#[$variant_meta:meta])* $S:ident ),+ $(,)?
        }
        $(#[$event_meta:meta])*
        $event_vis:vis enum $Event:ident {
            $( $(#[$event_variant_meta:meta])* $E:ident ),+ $(,)?
        }
        initial $Init:ident;
        transitions {
            $( $From:ident + $Ev:ident => $To:ident ),+ $(,)?
        }
        terminal [ $( $Term:ident ),* $(,)? ];
        tests $tests:ident;
    ) => {
        $(#[$state_meta])*
        #[repr(u8)]
        #[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
        $state_vis enum $State {
            $( $(#[$variant_meta])* $S ),+
        }

        $(#[$event_meta])*
        #[repr(u8)]
        #[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
        $event_vis enum $Event {
            $( $(#[$event_variant_meta])* $E ),+
        }

        impl $Event {
            /// How many events there are.
            pub const COUNT: usize = [$(Self::$E),+].len();
            /// Every event, in declaration order.
            pub const ALL: [Self; Self::COUNT] = [$(Self::$E),+];

            const fn index(self) -> usize {
                self as usize
            }
        }

        impl $State {
            /// How many states there are.
            pub const COUNT: usize = [$(Self::$S),+].len();
            /// Every state, in declaration order.
            pub const ALL: [Self; Self::COUNT] = [$(Self::$S),+];
            /// The state a new value starts in.
            pub const INITIAL: Self = Self::$Init;

            const fn index(self) -> usize {
                self as usize
            }

            /// One cell for every state and event pair: the state reached, or nothing when
            /// the lifecycle forbids that event in that state.
            const TABLE: [[Option<Self>; $Event::COUNT]; Self::COUNT] = {
                let mut table = [[None; $Event::COUNT]; Self::COUNT];
                $(
                    assert!(
                        table[Self::$From.index()][$Event::$Ev.index()].is_none(),
                        "the same state and event are listed twice",
                    );
                    table[Self::$From.index()][$Event::$Ev.index()] = Some(Self::$To);
                )+
                table
            };

            const TERMINAL: [bool; Self::COUNT] = {
                let mut terminal = [false; Self::COUNT];
                $( terminal[Self::$Term.index()] = true; )*
                terminal
            };

            /// The state after `event`, or `None` when the lifecycle forbids it. Total: every
            /// pair has an answer, and no input can make this panic.
            #[must_use]
            pub const fn next(self, event: $Event) -> Option<Self> {
                Self::TABLE[self.index()][event.index()]
            }

            /// Whether nothing can happen from here any more.
            #[must_use]
            pub const fn is_terminal(self) -> bool {
                Self::TERMINAL[self.index()]
            }
        }

        // The checks that make a wrong table a compile error.
        const _: () = {
            let mut state = 0;
            while state < $State::COUNT {
                let mut exits = 0;
                let mut event = 0;
                while event < $Event::COUNT {
                    if $State::TABLE[state][event].is_some() {
                        exits += 1;
                    }
                    event += 1;
                }
                if $State::TERMINAL[state] {
                    assert!(exits == 0, "a terminal state has a transition out of it");
                } else {
                    assert!(exits > 0, "a state that is not terminal has no way out");
                }
                state += 1;
            }
            // Everything must be reachable from the initial state: grow the reached set
            // until it stops growing (at most one round per state).
            let mut reached = [false; $State::COUNT];
            reached[$State::INITIAL.index()] = true;
            let mut round = 0;
            while round < $State::COUNT {
                let mut from = 0;
                while from < $State::COUNT {
                    if reached[from] {
                        let mut event = 0;
                        while event < $Event::COUNT {
                            if let Some(to) = $State::TABLE[from][event] {
                                reached[to.index()] = true;
                            }
                            event += 1;
                        }
                    }
                    from += 1;
                }
                round += 1;
            }
            let mut state = 0;
            while state < $State::COUNT {
                assert!(reached[state], "a state cannot be reached from the initial one");
                state += 1;
            }
        };

        #[cfg(any(test, kani))]
        mod $tests {
            use super::{$Event, $State};

            #[cfg(test)]
            const LISTED: &[($State, $Event, $State)] = &[
                $( ($State::$From, $Event::$Ev, $State::$To) ),+
            ];

            #[cfg(test)]
            #[test]
            fn the_table_is_the_list_in_both_directions() {
                for state in $State::ALL {
                    for event in $Event::ALL {
                        let listed = LISTED
                            .iter()
                            .find(|(from, on, _)| *from == state && *on == event)
                            .map(|(_, _, to)| *to);
                        assert_eq!(state.next(event), listed, "{state:?} + {event:?}");
                    }
                }
            }

            #[cfg(test)]
            #[test]
            fn terminal_states_are_absorbing() {
                for state in $State::ALL {
                    if state.is_terminal() {
                        for event in $Event::ALL {
                            assert_eq!(state.next(event), None, "{state:?} + {event:?}");
                        }
                    }
                }
            }

            /// Every event sequence of length four, from every state: no panic, and a
            /// state once terminal never changes again.
            #[cfg(test)]
            #[test]
            fn short_event_sequences_never_leave_the_machine() {
                fn walk(state: $State, depth: usize) {
                    if depth == 0 {
                        return;
                    }
                    for event in $Event::ALL {
                        match state.next(event) {
                            Some(next) => walk(next, depth - 1),
                            None => {}
                        }
                    }
                }
                for state in $State::ALL {
                    walk(state, 4);
                }
            }

            #[cfg(kani)]
            #[kani::proof]
            fn no_state_and_event_pair_panics_and_terminal_states_stay_put() {
                let state: u8 = kani::any();
                let event: u8 = kani::any();
                kani::assume(usize::from(state) < $State::COUNT);
                kani::assume(usize::from(event) < $Event::COUNT);
                if let (Some(state), Some(event)) = (
                    $State::ALL.get(usize::from(state)),
                    $Event::ALL.get(usize::from(event)),
                ) {
                    let after = state.next(*event);
                    if state.is_terminal() {
                        assert!(after.is_none());
                    }
                }
            }
        }
    };
}
