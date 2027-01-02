//! Seller lifecycle, onboarding requirements, and submissions.

mod onboarding;
mod ports;
mod requirements;
mod sellers;
mod sql;
mod submissions;

pub use onboarding::{Onboarding, RequirementStatus, evaluate};
pub use ports::Marketplace;
pub use requirements::{
    Requirement, RequirementInput, create_requirement, delete_requirement, ensure_defaults,
    list_requirements, requirement, update_requirement,
};
pub use sellers::{
    ProfileUpdate, Seller, SellerInput, approve, create, delete, get, invite, list, reject, reopen,
    start_onboarding, submit_for_review, suspend, update, update_profile,
};
pub use submissions::{
    Submission, SubmissionInput, accept_submission, create_submission, get_submission,
    list_submissions, reject_submission, waive_submission,
};

pub const ENSURE_DEFAULTS: &str = "marketplace.ensure_defaults";

pub fn name() -> &'static str {
    "ecom-marketplace"
}
