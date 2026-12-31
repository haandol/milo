use cstore::{
    FactoryCheckVerification, FactoryCheckVerificationReason, FactoryCheckVerificationStatus,
    FactoryCheckVerificationStep,
};

testmods::dir!("tests/it");

fn excluded(name: &str, reason: Option<FactoryCheckVerificationReason>) -> FactoryCheckVerification {
    let check = FactoryCheckVerification::new(
        FactoryCheckVerificationStatus::Excluded,
        FactoryCheckVerificationStep::Check,
    );
    FactoryCheckVerification { name: name.into(), reason, ..check }
}
