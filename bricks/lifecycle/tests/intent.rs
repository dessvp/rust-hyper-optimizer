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
