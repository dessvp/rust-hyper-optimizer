//! The macro on a real lifecycle (a payment intent), compiled as a downstream crate under
//! the kit's strict lints. The tests the macro writes run here because this file is a test
//! target: `the_table_is_the_list_in_both_directions` and the others in `intent_table_tests`.

lifecycle::lifecycle! {
    /// Where an intent is.
    pub enum IntentState {
        /// Created, not confirmed.
        RequiresConfirmation,
        /// Confirmed, being settled.
        Processing,
        /// Paid.
        Succeeded,
        /// Settlement failed.
        Failed,
        /// Canceled before confirmation.
        Canceled,
    }
    /// What can happen to an intent.
    pub enum IntentEvent {
        /// The client confirms.
        Confirm,
        /// The processor reports the outcome as success.
        Succeed,
        /// The processor reports the outcome as failure.
        Fail,
        /// The client cancels.
        Cancel,
    }
    initial RequiresConfirmation;
    transitions {
        RequiresConfirmation + Confirm => Processing,
        RequiresConfirmation + Cancel => Canceled,
        Processing + Succeed => Succeeded,
        Processing + Fail => Failed,
    }
    terminal [Succeeded, Failed, Canceled];
    tests intent_table_tests;
}

#[test]
fn the_specified_lifecycle_holds() {
    use IntentEvent::{Cancel, Confirm, Fail, Succeed};
    use IntentState::{Canceled, Failed, Processing, RequiresConfirmation, Succeeded};
    assert_eq!(RequiresConfirmation.next(Confirm), Some(Processing));
    assert_eq!(RequiresConfirmation.next(Cancel), Some(Canceled));
    assert_eq!(Processing.next(Succeed), Some(Succeeded));
    assert_eq!(Processing.next(Fail), Some(Failed));
    // Cancel is allowed only before confirmation.
    assert_eq!(Processing.next(Cancel), None);
    assert_eq!(RequiresConfirmation.next(Succeed), None);
    assert_eq!(IntentState::INITIAL, RequiresConfirmation);
    assert_eq!(IntentState::COUNT, 5);
    assert_eq!(IntentEvent::COUNT, 4);
}

#[test]
fn wire_names_codes_and_the_allowed_events_are_generated() {
    use IntentEvent::{Cancel, Confirm};
    use IntentState::{Processing, RequiresConfirmation, Succeeded};
    assert_eq!(RequiresConfirmation.name(), "requires_confirmation");
    assert_eq!(IntentEvent::Succeed.name(), "succeed");
    assert_eq!(IntentState::from_name("processing"), Some(Processing));
    assert_eq!(IntentState::from_name("Processing"), None);
    assert_eq!(IntentEvent::from_name("cancel"), Some(Cancel));
    assert_eq!(Succeeded.code(), 2);
    assert_eq!(IntentState::from_code(2), Some(Succeeded));
    assert_eq!(IntentState::from_code(5), None);
    assert_eq!(
        RequiresConfirmation.allowed().collect::<Vec<_>>(),
        [Confirm, Cancel]
    );
    assert_eq!(Succeeded.allowed().count(), 0);
    // The same answers through the traits generic code uses.
    assert_eq!(through_the_trait(Processing), ("processing", 2));
}

fn through_the_trait<M: lifecycle::Machine>(state: M) -> (&'static str, usize) {
    (state.name(), state.allowed().count())
}
