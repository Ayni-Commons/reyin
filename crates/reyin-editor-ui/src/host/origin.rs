//! The one mint point (BAT-78): the only place that turns a person's confirmation
//! into authority.
//!
//! * [`person_start`] builds the start of a batch from a local file the person chose.
//! * [`user_confirmation`] builds the confirmation the five confirmed control calls need.
//! * [`start_batch`] is the whole start of a person's batch: it consumes the answer,
//!   plans under the person's origin, lets the caller compare that plan with what the preview
//!   showed, and only then starts, with the person-start inside the one `FnOnce` hook that
//!   authorises one batch start. The person-start never leaves this file.
//! * [`host_confirmation`] is the proof the two calls of step 5 that the daemon does not confirm
//!   (`resolve_interrupted`, `release`) need: they can print a label twice or start a flow's batch,
//!   so the editor asks the person in a native window first. Like the other two it is bound to the
//!   whole [`Operation`].
//!
//! Both consume a [`NativeAnswer`], which only a native dialog can produce
//! ([`crate::host::confirm`]). Nothing else in the crate names the constructors they call
//! (test `mint_points::one_site_for_confirmation_and_person_start`), so page script, which can
//! fire any click handler but cannot press a button of an operating-system dialog, cannot reach
//! either. A call with anything but an answer does not compile (the answer type has no public
//! constructor), and an answer is checked against the whole operation it is spent on: the kind, the
//! target, the revision and the digest the dialog showed. An answer for one run, flow or
//! summary is refused for another of the same kind, and the answer is consumed either way.
//!
//! ```compile_fail,E0061
//! let _ = reyin_editor_ui::host::origin::person_start(());
//! ```
//!
//! ```compile_fail,E0308
//! use reyin_editor_ui::host::confirm::Operation;
//! fn spend(op: &Operation) {
//!     let _ = reyin_editor_ui::host::origin::user_confirmation((), op);
//! }
//! ```

use super::confirm::{ConfirmKind, NativeAnswer, Operation};
use reyin::batch::pack::{PackPlan, PackSpec};
use reyin::batch::queue::ReleaseOutcome;
use reyin::batch::{
    BatchPlan, BatchSpec, PlanOrigin, StartMode, StartOptions, StartedBatch, StartedPack,
};
use reyin::blocking::{BlockingBatchService, BlockingPackService};
use reyin::data::Budget;
use reyin::data::pack::SecretText;
use reyin_editor_core::screens::pack::key::SecretInput;
use reyin_model::queue::{ConfirmationToken, QueueRevision};

/// An answer was given for another operation than the one it is spent on.
#[derive(Debug, PartialEq, Eq)]
pub struct WrongOperation {
    /// What the call needs.
    pub expected: Operation,
    /// What the answer was for.
    pub got: Operation,
}

/// A person started this batch: the origin and value source of a batch from a local file. The
/// answer must be for `expected`, a [`ConfirmKind::StartBatch`] operation.
///
/// # Errors
/// [`WrongOperation`] when the answer was given for another operation.
pub fn person_start(
    answer: NativeAnswer,
    expected: &Operation,
) -> Result<reyin::batch::LocalUser, Box<WrongOperation>> {
    if expected.kind() != ConfirmKind::StartBatch || !answer.operation().is_same_as(expected) {
        return Err(refusal(&answer, expected));
    }
    // One answer, one start: the answer is consumed here.
    drop(answer);
    Ok(reyin::batch::LocalUser::from_start(
        reyin_core::LocalUserStart::new(reyin_local_origin::LocalUserProof::editor_start()),
    ))
}

/// A person confirmed this control call. `expected` is the operation of the call being made (any
/// kind but [`ConfirmKind::StartBatch`], which confirms a person's own batch, and the two
/// host-asked kinds of step 5, which no daemon confirms; see [`host_confirmation`]): the answer must
/// be for the same kind, target, revision and digest.
///
/// # Errors
/// [`WrongOperation`] when the answer was given for another operation, or `expected` is a batch
/// start.
pub fn user_confirmation(
    answer: NativeAnswer,
    expected: &Operation,
) -> Result<reyin::control::UserConfirmation, Box<WrongOperation>> {
    if matches!(
        expected.kind(),
        ConfirmKind::StartBatch
            | ConfirmKind::ResolveBatch
            | ConfirmKind::ReleaseBatch
            | ConfirmKind::StartPack
            | ConfirmKind::QueuePack
            | ConfirmKind::ResumePack
            | ConfirmKind::PrintQueue
            | ConfirmKind::ContinueQueueGroup
            | ConfirmKind::SecretTransport
            | ConfirmKind::ImportPack
            | ConfirmKind::DeletePack
            | ConfirmKind::RestorePack
    ) || !answer.operation().is_same_as(expected)
    {
        return Err(refusal(&answer, expected));
    }
    drop(answer);
    Ok(reyin::control::UserConfirmation::from_person_action())
}

fn refusal(answer: &NativeAnswer, expected: &Operation) -> Box<WrongOperation> {
    Box::new(WrongOperation {
        expected: expected.clone(),
        got: answer.operation().clone(),
    })
}

/// A person confirmed a call the host asks about itself (the daemon needs no confirmation for it).
/// It cannot be made outside this file, copied or kept, and it names the kind it was given for.
#[derive(Debug)]
#[must_use = "a confirmation that is not used confirms nothing"]
pub struct HostConfirmed {
    operation: Operation,
}

impl HostConfirmed {
    /// What the person confirmed.
    #[must_use]
    pub fn kind(&self) -> ConfirmKind {
        self.operation.kind()
    }

    /// The whole operation the person confirmed: the batch, and what the window said about it.
    #[must_use]
    pub fn operation(&self) -> &Operation {
        &self.operation
    }
}

/// The proof for a host-asked call: the answer must be for exactly `expected` (the same kind,
/// target, revision and digest), and `expected` must be [`ConfirmKind::ResolveBatch`] or
/// [`ConfirmKind::ReleaseBatch`].
///
/// # Errors
/// [`WrongOperation`] when the answer was given for another operation, or `expected` is not a
/// host-asked kind.
pub fn host_confirmation(
    answer: NativeAnswer,
    expected: &Operation,
) -> Result<HostConfirmed, Box<WrongOperation>> {
    if !matches!(
        expected.kind(),
        ConfirmKind::ResolveBatch
            | ConfirmKind::ReleaseBatch
            | ConfirmKind::ResumePack
            | ConfirmKind::PrintQueue
            | ConfirmKind::ContinueQueueGroup
            | ConfirmKind::ImportPack
            | ConfirmKind::DeletePack
            | ConfirmKind::RestorePack
    ) || !answer.operation().is_same_as(expected)
    {
        return Err(refusal(&answer, expected));
    }
    drop(answer);
    Ok(HostConfirmed {
        operation: expected.clone(),
    })
}

/// What the caller decides after it has compared the person's plan with the preview.
#[derive(Debug)]
pub enum Verdict<T> {
    /// Start the batch.
    Start,
    /// Do not start: hand `T` back (the plan changed, or the person must see the first real
    /// check of the rows and confirm again). The person-start is dropped unused.
    Hold(T),
}

/// How a person's start ended.
#[derive(Debug)]
pub enum Started<T> {
    /// The batch was started, or the key already named one (`created` false).
    Batch(StartedBatch),
    /// The caller held it back.
    Held(T),
}

/// Why a person's start did not happen.
#[derive(Debug)]
pub enum StartError {
    /// The answer was given for another operation.
    WrongOperation(Box<WrongOperation>),
    /// The plan under the person's origin could not be made.
    Plan(reyin::Error),
    /// The service refused the start.
    Start(reyin::Error),
    /// The plan made for a person's start was not made under the origin the call needs (a typed start of any pack but the built-in key backup set is refused with this too).
    NotPersonPlan,
    /// The typed key is not a key the engine accepts (empty, a control character, a line break in
    /// a one-line key). Nothing of the value is in this variant.
    KeyInvalid,
    /// The engine refused the key (it is in the title, the key or the options; the plan is not
    /// from a person; a size limit). Only the error's code travels, never its text.
    KeyRefused(reyin::ErrorCode),
}

/// A person's start: the whole of it, in the one file that may hold the person-start.
///
/// 1. The answer must be for `operation`, a [`ConfirmKind::StartBatch`] operation (and is consumed).
/// 2. The spec is planned **under the person's origin**, so a plan read from a local file is
///    checked as a person's.
/// 3. `check` compares that plan with what the preview showed and says [`Verdict::Start`] or
///    holds it back.
/// 4. The batch starts with `key` (a second start with the same key returns the same batch and
///    prints nothing twice). The person-start goes into the `FnOnce` hook of
///    `start_plan_with`, so it authorises this one start and cannot be used again; the service
///    refuses a start whose plan origin and host disagree before it touches the journal.
///
/// # Errors
/// See [`StartError`].
pub fn start_batch<T>(
    answer: NativeAnswer,
    operation: &Operation,
    service: &BlockingBatchService,
    spec: BatchSpec,
    budget: Budget,
    key: &str,
    check: impl FnOnce(&BatchPlan) -> Verdict<T>,
) -> Result<Started<T>, StartError> {
    let user = person_start(answer, operation).map_err(StartError::WrongOperation)?;
    let plan = service
        .plan_with_origin(spec, user.plan_origin(), budget)
        .map_err(StartError::Plan)?;
    match check(&plan) {
        Verdict::Hold(held) => Ok(Started::Held(held)),
        Verdict::Start => service
            .start_plan_with(plan, key, StartMode::Immediate, move |host| {
                host.with_local_user(&user)
            })
            .map(Started::Batch)
            .map_err(StartError::Start),
    }
}

/// How a pack start or queue add ended.
#[derive(Debug)]
pub enum PackSent<T> {
    /// A run was started (or the key already named one).
    Started(StartedPack),
    /// The plan was added to the queue.
    Queued(reyin::batch::queue::ItemId),
    /// The caller held it back (the plan changed).
    Held(T),
}

/// A person's pack start: the answer must be for `operation`, a
/// [`ConfirmKind::StartPack`] operation, and is consumed. The pack is planned **under the person's
/// origin**, `check` compares that plan with what the check step showed, and only then does the
/// run start, with the person's value source inside the one `FnOnce` hook of `start_pack_with`
/// (scoped to this run; the service's own run service never carries it).
///
/// # Errors
/// See [`StartError`].
pub fn start_pack<T>(
    answer: NativeAnswer,
    operation: &Operation,
    service: &BlockingPackService,
    spec: PackSpec,
    budget: Budget,
    opts: StartOptions,
    check: impl FnOnce(&PackPlan) -> Verdict<T>,
) -> Result<PackSent<T>, StartError> {
    if operation.kind() != ConfirmKind::StartPack || !answer.operation().is_same_as(operation) {
        return Err(StartError::WrongOperation(refusal(&answer, operation)));
    }
    // One answer, one start: the answer is consumed here.
    drop(answer);
    let user = reyin::batch::LocalUser::from_start(reyin_core::LocalUserStart::new(
        reyin_local_origin::LocalUserProof::editor_start(),
    ));
    let plan = service
        .plan_pack_with_origin(spec, user.plan_origin(), budget)
        .map_err(StartError::Plan)?;
    // The plan must have been made as a person's: the service refuses a start whose plan origin and
    // run host disagree, and this says so before anything is started.
    if !plan.preview().origin.is_local_file() {
        return Err(StartError::NotPersonPlan);
    }
    match check(&plan) {
        Verdict::Hold(held) => Ok(PackSent::Held(held)),
        Verdict::Start => service
            .start_pack_with(plan, opts, move |runs| runs.with_local_user(&user))
            .map(PackSent::Started)
            .map_err(StartError::Start),
    }
}

/// A person's start of the built-in key backup set with the public fields **typed in the editor**
/// and the private key typed at print time (LP-840). The one function that makes the
/// editor-typed plan origin, and so the only way to plan trusted values and to take a typed key
/// into a plan. It is [`start_pack_with_key`] under the typed origin; the rules there (answer
/// kinds, the key turned into a secret here and nowhere else, codes and never text) hold here too.
///
/// 1. The answer must be for `operation` (a [`ConfirmKind::StartPack`], or a
///    [`ConfirmKind::SecretTransport`] when `transport_ack` is set) and is consumed. The one
///    person-start it makes gives both the typed origin and the run's value source: no second token.
/// 2. Only the built-in key backup set qualifies, compared whole (`spec.pack` must equal the
///    embedded pack, not only carry its id), so a user's pack never gets trusted values from a form.
///    Its member templates must be the built-in key labels the pack names, one per member, and the
///    printers may only name the pack's roles. Anything else is refused as [`StartError::NotPersonPlan`] before any plan is made.
/// 3. The spec is planned with `untrusted_values = false` under the typed origin. The engine
///    refuses a table that has provenance (a file's table), so only records typed here pass.
/// 4. `check` compares the plan with what the check step showed; only then does the run start, with
///    the person's value source in the one `FnOnce` hook of `start_pack_with`. The service refuses
///    a start whose plan origin and host disagree before it touches the journal.
///
/// # Errors
/// See [`StartError`].
#[allow(clippy::too_many_arguments)]
pub fn start_pack_typed<T>(
    answer: NativeAnswer,
    operation: &Operation,
    service: &BlockingPackService,
    spec: PackSpec,
    budget: Budget,
    opts: StartOptions,
    slot: &PromptSlot<'_>,
    input: &SecretInput,
    transport_ack: bool,
    check: impl FnOnce(&PackPlan) -> Verdict<T>,
) -> Result<PackSent<T>, StartError> {
    let wanted = if transport_ack {
        ConfirmKind::SecretTransport
    } else {
        ConfirmKind::StartPack
    };
    if operation.kind() != wanted || !answer.operation().is_same_as(operation) {
        return Err(StartError::WrongOperation(refusal(&answer, operation)));
    }
    drop(answer);
    let builtin = reyin::data::pack::BuiltinPacks::get(reyin::data::pack::KEY_BACKUP_SET_ID);
    if builtin != Some(&spec.pack) || !members_are_builtin(&spec) {
        return Err(StartError::NotPersonPlan);
    }
    let mut spec = spec;
    spec.untrusted_values = false;
    let user = reyin::batch::LocalUser::from_start(reyin_core::LocalUserStart::new(
        reyin_local_origin::LocalUserProof::editor_start(),
    ));
    // A start from another entry point has no typed origin: refused like any other wrong plan.
    let typed_origin = user.typed_plan_origin().ok_or(StartError::NotPersonPlan)?;
    let plan = service
        .plan_pack_with_origin(spec, typed_origin, budget.clone())
        .map_err(StartError::Plan)?;
    if !plan.preview().origin.is_editor_typed() {
        return Err(StartError::NotPersonPlan);
    }
    let secret = SecretText::from_prompt(input.expose_for_host(), slot.multiline)
        .map_err(|_| StartError::KeyInvalid)?;
    let plan = match service.supply_secret(plan, slot.member, slot.key, secret, budget) {
        Ok(plan) => plan,
        Err(refused) => return Err(StartError::KeyRefused(refused.error.code)),
    };
    match check(&plan) {
        Verdict::Hold(held) => Ok(PackSent::Held(held)),
        Verdict::Start => {
            let mut opts = opts;
            opts.secret_transport_ack = transport_ack;
            service
                .start_pack_with(plan, opts, move |runs| runs.with_local_user(&user))
                .map(PackSent::Started)
                .map_err(StartError::Start)
        }
    }
}

/// Whether the spec's member templates and printer roles are exactly the built-in key backup
/// set's: one template per pack member, each equal to the built-in `key:` preset it names, and
/// printers only for the pack's roles. The pack definition alone does not bind them (P-2).
fn members_are_builtin(spec: &PackSpec) -> bool {
    let pack = &spec.pack;
    if spec.members.len() != pack.members.len() {
        return false;
    }
    let members_ok = pack.members.iter().all(|pm| {
        let mut given = spec.members.iter().filter(|m| m.member_id == pm.id);
        match (given.next(), given.next()) {
            (Some(m), None) => super::templates::key_preset_document(&pm.template.id)
                .is_some_and(|doc| doc == m.template),
            _ => false,
        }
    });
    let roles: std::collections::BTreeSet<&str> = pack
        .members
        .iter()
        .map(|m| m.printer_role.as_str())
        .collect();
    members_ok && spec.printers.keys().all(|r| roles.contains(r.as_str()))
}

/// The origin a plan is *shown* under when the pack asks for a key. The engine refuses a
/// pack with a prompt for an unattended source (LP-841), so the check step plans it as the
/// person's own file. This is a plan origin and nothing more: it carries no value source and no
/// run authority; the plan waits for a key that nobody has supplied; the host keeps only plain data
/// read from it (the plan object never leaves the planning call); and the engine refuses to start a
/// plan that still waits for a key (`PackNeedsSecret`). Every start still needs a native answer
/// ([`start_pack_with_key`]) and plans again.
///
/// The proof is spent for planning only: the `LocalUser` is dropped inside this function and only
/// the plan origin leaves. Its one caller is the plan call of `host/pack.rs` (scan test
/// `preview_plan_origin_has_one_caller`, so nothing else can reach it); the start and queue paths
/// take their origin from a native answer, never from here.
#[must_use]
pub fn preview_plan_origin() -> PlanOrigin {
    reyin::batch::LocalUser::from_start(reyin_core::LocalUserStart::new(
        reyin_local_origin::LocalUserProof::editor_start(),
    ))
    .plan_origin()
}

/// The origin the entry form's plan is *shown* under: the typed origin, for the check
/// step of a plan made from the form's own table (a table with no provenance, which the local-file
/// preview origin would refuse). Like [`preview_plan_origin`] it is a plan origin and nothing more:
/// no value source, no run authority, no key (the plan waits for one); the plan object never leaves
/// the planning call; and every start still needs a native answer and plans again in
/// [`start_pack_typed`].
///
/// **It checks the pack itself.** It takes the pack the plan is for and compares it whole with the
/// built-in key backup set (as [`start_pack_typed`] does); for any other pack, a user's copy
/// included, it gives nothing. It is visible to the host module only (`pub(super)`: no other
/// crate or module can name it, see the doc test below), and its one caller is the plan call of
/// `host/pack.rs` (scan test `preview_entry_origin_has_one_caller`).
///
/// ```compile_fail,E0603
/// let _ = reyin_editor_ui::host::origin::preview_entry_origin;
/// ```
#[must_use]
pub(super) fn preview_entry_origin(pack: &reyin::data::pack::LabelPack) -> Option<PlanOrigin> {
    let builtin = reyin::data::pack::BuiltinPacks::get(reyin::data::pack::KEY_BACKUP_SET_ID);
    if builtin != Some(pack) {
        return None;
    }
    reyin::batch::LocalUser::from_start(reyin_core::LocalUserStart::new(
        reyin_local_origin::LocalUserProof::editor_start(),
    ))
    .typed_plan_origin()
}

/// Which prompt of the pack the typed key answers: named by the host from the pack file, never by
/// the page.
pub struct PromptSlot<'a> {
    /// The member that asks.
    pub member: &'a str,
    /// The variable key of the prompt.
    pub key: &'a str,
    /// The key may have several lines.
    pub multiline: bool,
}

/// A person's pack start with a key typed at print time. The answer must be for
/// `operation`: a [`ConfirmKind::StartPack`] operation when `transport_ack` is false, or a
/// [`ConfirmKind::SecretTransport`] operation when it is true (the person confirmed, for this run
/// only, that the key may travel over a link that is not encrypted). The answer is consumed.
///
/// The key is turned into the engine's zeroizing secret **here and nowhere else**, for this one
/// call, and goes into the plan under the person's origin; `input` is only borrowed, so the caller
/// can try again after a refusal that needs a second answer, and wipes it when it is done. Every
/// refusal comes back as a code, never as the value or any text derived from it.
///
/// # Errors
/// See [`StartError`].
#[allow(clippy::too_many_arguments)]
pub fn start_pack_with_key<T>(
    answer: NativeAnswer,
    operation: &Operation,
    service: &BlockingPackService,
    spec: PackSpec,
    budget: Budget,
    opts: StartOptions,
    slot: &PromptSlot<'_>,
    input: &SecretInput,
    transport_ack: bool,
    check: impl FnOnce(&PackPlan) -> Verdict<T>,
) -> Result<PackSent<T>, StartError> {
    let wanted = if transport_ack {
        ConfirmKind::SecretTransport
    } else {
        ConfirmKind::StartPack
    };
    if operation.kind() != wanted || !answer.operation().is_same_as(operation) {
        return Err(StartError::WrongOperation(refusal(&answer, operation)));
    }
    drop(answer);
    let user = reyin::batch::LocalUser::from_start(reyin_core::LocalUserStart::new(
        reyin_local_origin::LocalUserProof::editor_start(),
    ));
    let plan = service
        .plan_pack_with_origin(spec, user.plan_origin(), budget.clone())
        .map_err(StartError::Plan)?;
    if !plan.preview().origin.is_local_file() {
        return Err(StartError::NotPersonPlan);
    }
    let secret = SecretText::from_prompt(input.expose_for_host(), slot.multiline)
        .map_err(|_| StartError::KeyInvalid)?;
    let plan = match service.supply_secret(plan, slot.member, slot.key, secret, budget) {
        Ok(plan) => plan,
        Err(refused) => return Err(StartError::KeyRefused(refused.error.code)),
    };
    match check(&plan) {
        Verdict::Hold(held) => Ok(PackSent::Held(held)),
        Verdict::Start => {
            let mut opts = opts;
            opts.secret_transport_ack = transport_ack;
            service
                .start_pack_with(plan, opts, move |runs| runs.with_local_user(&user))
                .map(PackSent::Started)
                .map_err(StartError::Start)
        }
    }
}

/// A pack added to the queue: the answer must be for a [`ConfirmKind::QueuePack`]
/// operation and is consumed. The queue is unattended by design (a queued plan never carries a
/// person's value source), so this plans **unattended**, the origin the queue will run it under,
/// compares, and adds. No person-start is made here.
///
/// # Errors
/// See [`StartError`].
pub fn queue_pack<T>(
    answer: NativeAnswer,
    operation: &Operation,
    service: &BlockingPackService,
    spec: PackSpec,
    budget: Budget,
    opts: StartOptions,
    check: impl FnOnce(&PackPlan) -> Verdict<T>,
) -> Result<PackSent<T>, StartError> {
    if operation.kind() != ConfirmKind::QueuePack || !answer.operation().is_same_as(operation) {
        return Err(StartError::WrongOperation(refusal(&answer, operation)));
    }
    drop(answer);
    let plan = service
        .plan_pack_with_origin(spec, PlanOrigin::unattended(), budget)
        .map_err(StartError::Plan)?;
    match check(&plan) {
        Verdict::Hold(held) => Ok(PackSent::Held(held)),
        Verdict::Start => service
            .queue_add(plan, opts)
            .map(PackSent::Queued)
            .map_err(StartError::Start),
    }
}

/// A queue scope this build does not know. Both scope enums are `#[non_exhaustive]`, so a later
/// variant must be refused, never widened to every printer.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct UnknownScope;

impl std::fmt::Display for UnknownScope {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("unknown queue scope")
    }
}

/// What a Print all or a Continue of the queue needs, as the operation's target: `all`, or the
/// printer. The operation names the scope; [`print_queue`] and [`continue_queue_group`] refuse a
/// call whose scope is not the one the person confirmed, and an unknown scope is refused here
/// rather than named "all".
///
/// # Errors
/// [`UnknownScope`] for a variant this build does not know.
pub fn queue_scope_target(scope: &reyin::batch::queue::PrintScope) -> Result<String, UnknownScope> {
    match scope {
        reyin::batch::queue::PrintScope::Printer(printer) => Ok(format!("printer:{}", printer.0)),
        reyin::batch::queue::PrintScope::All => Ok("all".to_owned()),
        _ => Err(UnknownScope),
    }
}

/// Why a release of the queue did not happen.
#[derive(Debug)]
pub enum ReleaseError {
    /// The answer was given for another operation, or for another scope.
    WrongOperation(Box<WrongOperation>),
    /// The contract owner refused (a backend or journal error).
    Queue(reyin_model::queue::QueueError),
    /// The service refused before the queue was reached.
    Service(reyin::Error),
    /// A scope this build does not know.
    UnknownScope,
}

/// The queue scope in the contract's terms: the owner behind the token API takes the contract's
/// `PrintScope`, while the host reads and names the engine's own. An unknown variant is refused,
/// never widened to every printer.
fn contract_scope(
    scope: &reyin::batch::queue::PrintScope,
) -> Result<reyin_model::queue::PrintScope, ReleaseError> {
    match scope {
        reyin::batch::queue::PrintScope::Printer(printer) => {
            Ok(reyin_model::queue::PrintScope::Printer(printer.clone()))
        }
        reyin::batch::queue::PrintScope::All => Ok(reyin_model::queue::PrintScope::All),
        _ => Err(ReleaseError::UnknownScope),
    }
}

/// The contract's answer as the host's.
fn release_outcome(outcome: reyin_model::queue::ReleaseOutcome) -> ReleaseOutcome {
    match outcome {
        reyin_model::queue::ReleaseOutcome::Released => ReleaseOutcome::Released,
        _ => ReleaseOutcome::Changed,
    }
}

/// The contract's token for the answer: minted here, from the revision the window stated, and only
/// after the answer was checked against the whole operation (kind, target, revision and digest).
/// The revision is what the person was shown; the owner compares it with its own under one lock
/// (Q1, Q15), so anything changed after that read releases nothing.
fn confirmed_revision(answer: &NativeAnswer, operation: &Operation) -> ConfirmationToken {
    debug_assert!(answer.operation().is_same_as(operation));
    ConfirmationToken::new(QueueRevision(operation.revision()))
}

/// Print the queue: the answer must be for `operation`, a [`ConfirmKind::PrintQueue`]
/// operation whose target names exactly `scope`, and is consumed. The revision the window stated
/// becomes the contract's [`ConfirmationToken`]; the owner compares it with its own and releases
/// the items of `scope` in one step, once ([`ReleaseOutcome::Changed`] when the queue moved on).
/// This is the only code that releases the queue's items for Print all (test
/// `queue_releases_are_made_only_in_origin_with_the_token`).
///
/// # Errors
/// See [`ReleaseError`].
pub fn print_queue(
    answer: NativeAnswer,
    operation: &Operation,
    service: &BlockingPackService,
    scope: reyin::batch::queue::PrintScope,
) -> Result<ReleaseOutcome, ReleaseError> {
    if operation.kind() != ConfirmKind::PrintQueue
        || !answer.operation().is_same_as(operation)
        || operation.target()
            != queue_scope_target(&scope).map_err(|_| ReleaseError::UnknownScope)?
    {
        return Err(ReleaseError::WrongOperation(refusal(&answer, operation)));
    }
    let contract_scope = contract_scope(&scope)?;
    let confirmation = confirmed_revision(&answer, operation);
    drop(answer);
    service
        .queue_print_all_confirmed(contract_scope, confirmation)
        .map(release_outcome)
        .map_err(ReleaseError::Queue)
}

/// Let one printer of the queue go on: the answer must be for `operation`, a
/// [`ConfirmKind::ContinueQueueGroup`] operation whose target names exactly `printer`, and is
/// consumed. As for [`print_queue`], the token carries the revision the window stated. The only
/// code that releases the queue's items for a printer.
///
/// # Errors
/// See [`ReleaseError`].
pub fn continue_queue_group(
    answer: NativeAnswer,
    operation: &Operation,
    service: &BlockingPackService,
    printer: &reyin_model::ids::PrinterId,
) -> Result<ReleaseOutcome, ReleaseError> {
    let target = queue_scope_target(&reyin::batch::queue::PrintScope::Printer(printer.clone()))
        .map_err(|_| ReleaseError::UnknownScope)?;
    if operation.kind() != ConfirmKind::ContinueQueueGroup
        || !answer.operation().is_same_as(operation)
        || operation.target() != target
    {
        return Err(ReleaseError::WrongOperation(refusal(&answer, operation)));
    }
    let confirmation = confirmed_revision(&answer, operation);
    drop(answer);
    service
        .queue_continue_group(printer, confirmation)
        .map(release_outcome)
        .map_err(ReleaseError::Queue)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::host::confirm::{ConfirmKind, ConfirmPort, ConfirmSummary, TestPort};

    fn op(kind: ConfirmKind) -> Operation {
        Operation::target_only(kind, "t")
    }

    fn summary(operation: Operation) -> ConfirmSummary {
        let mut summary = ConfirmSummary::new(operation);
        summary.labels = Some(3);
        summary.printers = Some(1);
        summary
    }

    #[test]
    fn person_start_needs_a_native_answer() {
        let port = TestPort::person(true);
        let start = op(ConfirmKind::StartBatch);
        let answer = port
            .ask(summary(start.clone()))
            .expect("the test person confirms");
        let user = person_start(answer, &start).expect("an answer for a batch start");
        assert!(
            user.value_source().is_local_user(),
            "a person's start is a local user"
        );
        // The confirmation for a control call is made the same way, from its own answer.
        let approve = op(ConfirmKind::ApproveImport);
        let answer = port.ask(summary(approve.clone())).expect("confirms");
        assert!(user_confirmation(answer, &approve).is_ok());
        assert_eq!(port.asked.get(), 2);
    }

    #[test]
    fn an_answer_for_one_kind_is_refused_for_another() {
        let port = TestPort::person(true);
        // A control-call answer cannot start a batch.
        let run = op(ConfirmKind::ConfirmRun);
        let answer = port.ask(summary(run.clone())).expect("confirms");
        let refused = person_start(answer, &op(ConfirmKind::StartBatch)).expect_err("wrong kind");
        assert_eq!(refused.expected, op(ConfirmKind::StartBatch));
        assert_eq!(refused.got, run);
        // A batch-start answer cannot confirm a control call, and one control answer cannot be spent on another.
        let answer = port
            .ask(summary(op(ConfirmKind::StartBatch)))
            .expect("confirms");
        assert!(user_confirmation(answer, &run).is_err());
        let answer = port
            .ask(summary(op(ConfirmKind::ApproveImport)))
            .expect("confirms");
        assert!(user_confirmation(answer, &run).is_err());
        // Even a StartBatch answer cannot be spent as a control confirmation of "StartBatch".
        let start = op(ConfirmKind::StartBatch);
        let answer = port.ask(summary(start.clone())).expect("confirms");
        assert!(user_confirmation(answer, &start).is_err());
    }

    #[test]
    fn answer_for_operation_a_cannot_confirm_operation_b_of_the_same_kind() {
        // The residual of BA-23: the kind matches, one other part differs.
        let port = TestPort::person(true);
        let shown = Operation::new(ConfirmKind::ApproveImport, "flow-a", 3, "hash-1");
        for other in [
            Operation::new(ConfirmKind::ApproveImport, "flow-b", 3, "hash-1"),
            Operation::new(ConfirmKind::ApproveImport, "flow-a", 4, "hash-1"),
            Operation::new(ConfirmKind::ApproveImport, "flow-a", 3, "hash-2"),
        ] {
            let answer = port.ask(summary(shown.clone())).expect("confirms");
            let refused = user_confirmation(answer, &other).expect_err("another operation");
            assert_eq!(refused.got, shown);
            assert_eq!(refused.expected, other);
        }
        // The same operation is accepted.
        let answer = port.ask(summary(shown.clone())).expect("confirms");
        assert!(user_confirmation(answer, &shown).is_ok());
    }

    #[test]
    fn user_confirmation_refuses_every_batch_side_kind() {
        // The kinds the editor asks for itself are never control confirmations, even for an
        // answer that is for exactly that operation.
        let port = TestPort::person(true);
        for kind in [
            ConfirmKind::StartBatch,
            ConfirmKind::ResolveBatch,
            ConfirmKind::ReleaseBatch,
            ConfirmKind::StartPack,
            ConfirmKind::QueuePack,
            ConfirmKind::ResumePack,
            ConfirmKind::PrintQueue,
            ConfirmKind::ContinueQueueGroup,
            ConfirmKind::SecretTransport,
            ConfirmKind::ImportPack,
            ConfirmKind::DeletePack,
            ConfirmKind::RestorePack,
        ] {
            let operation = op(kind);
            let answer = port.ask(summary(operation.clone())).expect("confirms");
            assert!(user_confirmation(answer, &operation).is_err(), "{kind:?}");
        }
    }

    #[test]
    fn host_confirmation_compares_the_whole_operation_and_only_for_the_two_host_kinds() {
        let port = TestPort::person(true);
        let release = Operation::new(ConfirmKind::ReleaseBatch, "daemon:1", 1, "10");
        let answer = port.ask(summary(release.clone())).expect("confirms");
        let proof = host_confirmation(answer, &release).expect("the same operation");
        assert_eq!(proof.operation(), &release);
        assert_eq!(proof.kind(), ConfirmKind::ReleaseBatch);
        // Another batch, another number, another digest, another kind: each is refused.
        for other in [
            Operation::new(ConfirmKind::ReleaseBatch, "daemon:2", 1, "10"),
            Operation::new(ConfirmKind::ReleaseBatch, "daemon:1", 2, "10"),
            Operation::new(ConfirmKind::ReleaseBatch, "daemon:1", 1, "99"),
            Operation::new(ConfirmKind::ResolveBatch, "daemon:1", 1, "10"),
        ] {
            let answer = port.ask(summary(release.clone())).expect("confirms");
            assert!(host_confirmation(answer, &other).is_err(), "{other:?}");
        }
        // The kinds of the other mint functions are no host confirmation, answer or not.
        for kind in [
            ConfirmKind::StartBatch,
            ConfirmKind::ConfirmRun,
            ConfirmKind::ApproveImport,
        ] {
            let operation = op(kind);
            let answer = port.ask(summary(operation.clone())).expect("confirms");
            assert!(host_confirmation(answer, &operation).is_err(), "{kind:?}");
        }
    }

    #[test]
    fn unconfirmed_ask_returns_none_and_mints_nothing() {
        let port = TestPort::person(false);
        assert!(
            port.ask(summary(op(ConfirmKind::StartBatch))).is_none(),
            "no answer, so nothing to hand to the mint point"
        );
        assert_eq!(port.asked.get(), 1);
    }

    #[test]
    fn the_summary_holds_names_and_counts_not_payload_text() {
        let hostile = reyin_editor_core::screens::display_text("<b>x</b>\u{202E}\n", 80);
        let mut summary = ConfirmSummary::new(op(ConfirmKind::ConfirmRun));
        summary.name = Some(hostile);
        summary.labels = Some(240);
        summary.printers = Some(2);
        summary.destinations = Some(3);
        let body = summary.body();
        assert!(body.contains("Labels: 240") && body.contains("Printers: 2"));
        assert!(body.contains("Places it sends to: 3"));
        assert!(!body.contains('\u{202E}'));
    }

    #[test]
    fn summary_holds_counts_and_no_free_text() {
        // Every field of a summary but the name is a number or a fixed word: nothing a payload,
        // a file or a daemon reply can fill with text of its own.
        let mut summary = ConfirmSummary::new(op(ConfirmKind::ApproveImport));
        summary.destinations = Some(2);
        summary.templates = Some(1);
        summary.copies = Some(10);
        summary.notifications = Some(1);
        summary.printers = Some(1);
        let body = summary.body();
        for line in body.lines() {
            let fixed = line.split(": ").next().unwrap_or("");
            assert!(
                [
                    "Printers",
                    "Places it sends to",
                    "Label designs",
                    "Copies in all",
                    "Notifications",
                    "Only press Confirm if you started this yourself."
                ]
                .contains(&fixed)
                    || line == "Only press Confirm if you started this yourself.",
                "{line}"
            );
        }
    }

    // ---- the typed start ----------------------------------------------------------

    mod typed {
        use super::*;
        use reyin::batch::BatchState;
        use reyin::batch::pack::MemberSpec;
        use reyin::blocking::Manager;
        use reyin::data::Table;
        use reyin::data::pack::BuiltinPacks;
        use reyin::label::LabelDocument;
        use reyin::sim::{Emulator, SimDevice, SimProvider};
        use serde_json::{Value, json};
        use std::sync::Arc;
        use std::time::{Duration, Instant};

        /// Not a key: a canary that no output may hold.
        const KEY: &str = "TYPED-CANARY-NOT-A-REAL-KEY-0123456789";

        fn tvar(key: &str, required: bool) -> Value {
            json!({"key": key, "kind": {"type": "text", "maxLen": 200}, "label": key, "required": required})
        }

        fn el(id: &str, text: &str) -> Value {
            json!({"type": "text", "id": id,
                   "frame": {"x": 0, "y": 0, "w": 40000, "h": 8000},
                   "text": text, "sizePt": 9, "weight": 400})
        }

        fn template(variables: Value, elements: Vec<Value>) -> LabelDocument {
            let mut base: Value = serde_json::from_str(include_str!(
                "../../../reyin-templates/templates/samples/hello.json"
            ))
            .expect("sample");
            base["variables"] = variables;
            base["elements"] = Value::Array(elements);
            base["media"]["size"]["width"] = 50000.into();
            base["media"]["size"]["length"] = 40000.into();
            serde_json::from_value(base).expect("document")
        }

        /// The built-in key labels the pack names: the only member templates a typed start takes.
        fn members() -> Vec<MemberSpec> {
            let pack = BuiltinPacks::get(reyin::data::pack::KEY_BACKUP_SET_ID).expect("builtin");
            pack.members
                .iter()
                .map(|m| {
                    let doc = crate::host::templates::key_preset_document(&m.template.id)
                        .expect("preset");
                    MemberSpec::new(m.id.clone(), doc)
                })
                .collect()
        }

        /// Plain test templates: not the built-in ones, so a typed start refuses them.
        fn custom_members() -> Vec<MemberSpec> {
            let (name, ty, fp) = (
                tvar("key_name", true),
                tvar("key_type", false),
                tvar("fingerprint", false),
            );
            let secret = json!({"key": "key_text", "kind": {"type": "secret", "multiline": false},
                                "label": "key", "required": true});
            let plain = tvar("key_text", true);
            vec![
                MemberSpec::new(
                    "private",
                    template(
                        json!([name, ty, fp, secret]),
                        vec![el("n", "{{key_name}}"), el("k", "{{key_text}}")],
                    ),
                ),
                MemberSpec::new(
                    "public",
                    template(
                        json!([name, ty, fp, plain]),
                        vec![el("n", "{{key_name}}"), el("k", "{{key_text}}")],
                    ),
                ),
                MemberSpec::new(
                    "fingerprint",
                    template(
                        json!([name, tvar("fingerprint", true)]),
                        vec![el("n", "{{key_name}}"), el("f", "{{fingerprint}}")],
                    ),
                ),
            ]
        }

        const HEADERS: [&str; 4] = ["key_name", "key_type", "public_key", "fingerprint"];

        fn entered() -> Table {
            Table::from_entered(
                HEADERS,
                [[
                    "ci-signing",
                    "Ed25519",
                    "ssh-ed25519 AAAAC3NzaC1lZDI1NTE5AAAAIEXAMPLEONLY ci@example",
                    "SHA256:abc",
                ]],
            )
            .expect("entered table")
        }

        struct Rig {
            _dir: tempfile::TempDir,
            manager: Manager,
            service: reyin::blocking::BlockingPackService,
            devices: [SimDevice; 2],
            ids: [reyin::PrinterId; 2],
        }

        impl Rig {
            fn new() -> Self {
                let dir = tempfile::tempdir().expect("dir");
                let provider = SimProvider::new();
                let devices = [
                    SimDevice::new(Emulator::Zpl, "zebra-zd421-203", "t0"),
                    SimDevice::new(Emulator::Zpl, "zebra-zd421-203", "t1"),
                ];
                for d in &devices {
                    provider.add(d.clone());
                }
                let mut builder = reyin::Manager::builder()
                    .data_dir(dir.path())
                    .transport(Arc::new(provider));
                for driver in reyin::Drivers::all() {
                    builder = builder.driver(driver);
                }
                let manager = Manager::from_builder(builder).expect("manager");
                let id = |d: &SimDevice| {
                    manager
                        .add_manual(
                            reyin::transport::DeviceAddress {
                                kind: reyin::transport::TransportKind::Sim,
                                address: d.address(),
                            },
                            "zebra-zd421-203",
                        )
                        .expect("printer")
                        .id
                };
                let ids = [id(&devices[0]), id(&devices[1])];
                let service = manager
                    .pack_service(reyin::batch::PackSettings::default())
                    .expect("pack service");
                Self {
                    _dir: dir,
                    manager,
                    service,
                    devices,
                    ids,
                }
            }

            fn spec(&self, table: Table) -> PackSpec {
                let pack = BuiltinPacks::get(reyin::data::pack::KEY_BACKUP_SET_ID)
                    .expect("builtin")
                    .clone();
                let printers = [
                    ("card".to_owned(), self.ids[0].clone()),
                    ("small".to_owned(), self.ids[1].clone()),
                ]
                .into_iter()
                .collect();
                let mut spec = PackSpec::new(pack, members(), printers, table);
                spec.render_time =
                    Some(time::OffsetDateTime::from_unix_timestamp(1_700_000_000).expect("time"));
                spec
            }

            fn printed(&self) -> usize {
                self.devices.iter().map(|d| d.printed().len()).sum()
            }
        }

        impl Drop for Rig {
            fn drop(&mut self) {
                let _ = self.service.shutdown();
                let _ = self.manager.shutdown();
            }
        }

        fn key() -> SecretInput {
            let mut input = SecretInput::new();
            input.set(KEY.to_owned(), 0);
            input
        }

        const SLOT: PromptSlot<'static> = PromptSlot {
            member: "private",
            key: "key_text",
            multiline: false,
        };

        fn transport_op() -> Operation {
            Operation::target_only(ConfirmKind::SecretTransport, "typed")
        }

        fn start(
            rig: &Rig,
            spec: PackSpec,
            kind_op: &Operation,
            answer_for: Operation,
            verdict: bool,
        ) -> Result<PackSent<()>, StartError> {
            start_ack(rig, spec, kind_op, answer_for, verdict, true)
        }

        fn start_ack(
            rig: &Rig,
            spec: PackSpec,
            kind_op: &Operation,
            answer_for: Operation,
            verdict: bool,
            transport_ack: bool,
        ) -> Result<PackSent<()>, StartError> {
            let port = TestPort::person(true);
            let answer = port.ask(summary(answer_for)).expect("confirms");
            start_pack_typed(
                answer,
                kind_op,
                &rig.service,
                spec,
                Budget::default(),
                StartOptions::default(),
                &SLOT,
                &key(),
                transport_ack,
                |plan| {
                    // What the engine made: the typed origin, trusted values, a key in the plan.
                    let preview = plan.preview();
                    assert!(preview.origin.is_editor_typed() && !preview.origin.is_local_file());
                    assert!(!preview.untrusted_values);
                    assert!(plan.contains_secrets());
                    if verdict {
                        Verdict::Start
                    } else {
                        Verdict::Hold(())
                    }
                },
            )
        }

        #[test]
        fn typed_secret_is_local_origin() {
            // LP-840: a key typed by a person is a person's: the typed origin, trusted values, the
            // key accepted, and the run starts with a person's host (the service refuses the
            // start otherwise) and prints one label per member.
            let rig = Rig::new();
            let op = transport_op();
            let sent = start(&rig, rig.spec(entered()), &op, op.clone(), true).expect("starts");
            let PackSent::Started(started) = sent else {
                panic!("not started")
            };
            let end = Instant::now() + Duration::from_secs(30);
            loop {
                let state = rig.service.status(&started.id).expect("status").state;
                if state.is_finished() {
                    assert_eq!(state, BatchState::Completed);
                    break;
                }
                assert!(Instant::now() < end, "stuck in {state:?}");
                std::thread::sleep(Duration::from_millis(30));
            }
            assert_eq!(rig.printed(), 3, "one label per member");
        }

        #[test]
        fn the_plain_start_kind_is_asked_when_no_transport_ack_is_needed() {
            // The `StartPack` kind path: with no transport ack the call needs a plain start
            // answer, and a transport answer is refused for it (and the reverse above).
            let rig = Rig::new();
            let plain = Operation::target_only(ConfirmKind::StartPack, "typed");
            let held = start_ack(
                &rig,
                rig.spec(entered()),
                &plain,
                plain.clone(),
                false,
                false,
            )
            .expect("planned under a plain start answer");
            assert!(matches!(held, PackSent::Held(())));
            let t = transport_op();
            let r = start_ack(&rig, rig.spec(entered()), &t, t.clone(), true, false);
            assert!(matches!(r, Err(StartError::WrongOperation(_))), "{r:?}");
            assert_eq!(rig.printed(), 0);
        }

        #[test]
        fn an_unattended_plan_is_refused_with_a_person_host() {
            // The reverse of the typed rule (every start path, `PackRuns::start_from`): a plan
            // with no person behind it never starts on a person's host, so a person's value source
            // cannot be attached to an unattended plan.
            let rig = Rig::new();
            let pack = BuiltinPacks::get(reyin::data::pack::KEY_SET_LIST_ID)
                .expect("builtin")
                .clone();
            let printers = [
                ("public".to_owned(), rig.ids[0].clone()),
                ("fingerprint".to_owned(), rig.ids[1].clone()),
            ]
            .into_iter()
            .collect();
            let mut spec = PackSpec::new(pack, custom_members()[1..].to_vec(), printers, entered());
            spec.untrusted_values = true;
            let plan = rig.service.plan_pack(spec).expect("an unattended plan");
            assert!(!plan.preview().origin.is_person());
            let user = reyin::batch::LocalUser::from_start(reyin_core::LocalUserStart::new(
                reyin_local_origin::LocalUserProof::editor_start(),
            ));
            let r = rig
                .service
                .start_pack_with(plan, StartOptions::default(), move |runs| {
                    runs.with_local_user(&user)
                });
            assert!(
                r.is_err(),
                "an unattended plan started with a person's host"
            );
            assert_eq!(rig.printed(), 0);
        }

        #[test]
        fn a_held_plan_starts_nothing() {
            let rig = Rig::new();
            let op = transport_op();
            let sent = start(&rig, rig.spec(entered()), &op, op.clone(), false).expect("held");
            assert!(matches!(sent, PackSent::Held(())));
            assert_eq!(rig.printed(), 0);
        }

        #[test]
        fn the_answer_must_be_for_this_operation_and_kind() {
            let rig = Rig::new();
            let op = transport_op();
            // An answer for another target, for the plain start kind (the call asked for the
            // transport kind), and an operation of the wrong kind are all refused, plan or not.
            let other = Operation::target_only(ConfirmKind::SecretTransport, "other");
            let plain = Operation::target_only(ConfirmKind::StartPack, "typed");
            for (asked, answered) in [
                (op.clone(), other),
                (op.clone(), plain.clone()),
                (plain.clone(), plain),
            ] {
                let r = start(&rig, rig.spec(entered()), &asked, answered, true);
                assert!(matches!(r, Err(StartError::WrongOperation(_))), "{r:?}");
            }
            assert_eq!(rig.printed(), 0);
        }

        #[test]
        fn only_the_builtin_key_backup_set_may_be_typed() {
            let rig = Rig::new();
            let op = transport_op();
            // A user's pack, even one that copies the built-in id and every field but one, and the
            // other built-in pack, get no typed origin: refused before any plan is made.
            let mut renamed = rig.spec(entered());
            renamed.pack.name.push_str(" (mine)");
            let mut other = rig.spec(entered());
            other.pack = BuiltinPacks::get(reyin::data::pack::KEY_SET_LIST_ID)
                .expect("builtin")
                .clone();
            for spec in [renamed, other] {
                let r = start(&rig, spec, &op, op.clone(), true);
                assert!(matches!(r, Err(StartError::NotPersonPlan)), "{r:?}");
            }
            assert_eq!(rig.printed(), 0);
        }

        #[test]
        fn the_entry_preview_origin_refuses_any_pack_but_the_builtin_one() {
            // the preview origin checks the pack itself, whole, so a user's copy (a changed
            // name, a changed field), the list pack and an empty pack get no typed origin.
            let builtin = BuiltinPacks::get(reyin::data::pack::KEY_BACKUP_SET_ID)
                .expect("builtin")
                .clone();
            assert!(preview_entry_origin(&builtin).is_some());
            let mut renamed = builtin.clone();
            renamed.name.push_str(" (mine)");
            let mut other_id = builtin.clone();
            other_id.id.push('2');
            let list = BuiltinPacks::get(reyin::data::pack::KEY_SET_LIST_ID)
                .expect("builtin")
                .clone();
            for pack in [renamed, other_id, list] {
                assert!(preview_entry_origin(&pack).is_none(), "{}", pack.id);
            }
        }

        #[test]
        fn a_changed_member_template_or_printer_role_is_refused() {
            // P-2: the pack is the built-in one, but a member template is not the built-in
            // preset it names (or a member is missing, or a printer has no role): refused before
            // any plan is made.
            let rig = Rig::new();
            let op = transport_op();
            let mut edited = rig.spec(entered());
            edited.members[0].template.name.push_str(" (mine)");
            let mut swapped = rig.spec(entered());
            swapped.members = custom_members();
            let mut short = rig.spec(entered());
            short.members.pop();
            let mut role = rig.spec(entered());
            role.printers.insert("extra".to_owned(), rig.ids[0].clone());
            for spec in [edited, swapped, short, role] {
                let r = start(&rig, spec, &op, op.clone(), true);
                assert!(matches!(r, Err(StartError::NotPersonPlan)), "{r:?}");
            }
            assert_eq!(rig.printed(), 0);
        }

        #[test]
        fn the_flag_is_forced_off_only_inside_the_host_and_a_file_table_is_refused() {
            let rig = Rig::new();
            let op = transport_op();
            // The caller's untrusted flag does not matter: the host sets it for a typed start.
            let mut spec = rig.spec(entered());
            spec.untrusted_values = true;
            let sent = start(&rig, spec, &op, op.clone(), false).expect("planned");
            assert!(matches!(sent, PackSent::Held(())));
            // A table with provenance (a file's) is refused by the engine: the typed origin is for
            // records typed here, whatever the host asks.
            let mut b = reyin::data::TableBuilder::new(
                reyin::data::SourceInfo::new(reyin::data::Format::Csv),
                reyin::data::Limits::default(),
            );
            b.headers(HEADERS).expect("headers");
            b.push_text_row(2, ["n", "t", "pub", "fp"].map(str::to_owned))
                .expect("row");
            let mut file = b.finish();
            file.source.byte_len = 10;
            file.source.sha256 = "ab".repeat(32);
            let r = start(&rig, rig.spec(file), &op, op.clone(), true);
            assert!(matches!(r, Err(StartError::Plan(_))), "{r:?}");
            assert_eq!(rig.printed(), 0);
        }
    }
}
