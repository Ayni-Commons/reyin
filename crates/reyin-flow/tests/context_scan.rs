//! FL-59: the stored run context holds no secret value, and a stored output the scrubber had
//! to change is never reused after a restart.

#![allow(clippy::unwrap_used, clippy::expect_used)]

mod common;

use std::sync::Arc;

use common::*;
use reyin_flow::engine::{ActionRegistry, EngineDeps, FlowEngine};
use reyin_flow::testing::{
    FakeAction, FakeOutcome, FakeSecrets, ManualClock, MemoryFlowStore, MemoryRunStore, SeededRng,
};
use reyin_flow::*;
use serde_json::{Value, json};

const CANARY: &str = "hunter2-canary-secret-value";

struct Leaky;

impl ActionExecutor for Leaky {
    fn kind(&self) -> &'static str {
        "notify"
    }
    fn validate(&self, _: &Value) -> Vec<ParamIssue> {
        Vec::new()
    }
    fn execute<'a>(
        &'a self,
        cx: &'a StepContext,
        _: Value,
    ) -> BoxFuture<'a, Result<ActionOutput, ActionError>> {
        Box::pin(async move {
            let v = cx
                .secrets
                .get(&SecretRef::parse("shop-token").unwrap())
                .await
                .unwrap();
            let text = String::from_utf8(v.expose().to_vec()).unwrap();
            Ok(ActionOutput::new(
                json!({"echo": format!("got {text}"), "Authorization": "Bearer zzzzzzzzzz"}),
            ))
        })
    }
    fn defaults(&self) -> ActionDefaults {
        ActionDefaults::default()
    }
}

struct Mini {
    clock: ManualClock,
    runs: Arc<MemoryRunStore>,
    flows: Arc<MemoryFlowStore>,
    secrets: Arc<FakeSecrets>,
    http: Arc<FakeAction>,
}

impl Mini {
    fn engine(&self, seed: u64) -> FlowEngine {
        let mut reg = ActionRegistry::new();
        assert!(reg.register(Arc::new(Leaky)));
        assert!(reg.register(self.http.clone()));
        FlowEngine::new(EngineDeps::new(
            Arc::new(self.clock.clone()),
            Arc::new(SeededRng::new(seed)),
            self.secrets.clone(),
            reg,
            self.flows.clone(),
            self.runs.clone(),
        ))
    }
}

fn dump(c: &RunContext) -> String {
    format!("{} {} {}", c.payload, c.vars, c.outputs)
}

#[test]
fn context_scan_no_secrets() {
    let clock = ManualClock::new(Timestamp::from_millis(1_700_000_000_000));
    let m = Mini {
        runs: Arc::new(MemoryRunStore::new()),
        flows: Arc::new(MemoryFlowStore::new(Arc::new(clock.clone()))),
        secrets: Arc::new(FakeSecrets::new()),
        http: Arc::new(FakeAction::new("http_request").idempotent(true).attempts(3)),
        clock,
    };
    m.secrets.insert("shop-token", CANARY.as_bytes()).unwrap();
    let sim = Sim::new(&m.clock);
    let mut f = manual_flow(json!([
        {"id": "n", "kind": "notify", "params": {"connection": "local", "message": "hi"}},
        http_step("call"),
    ]));
    f["requires"] = json!({"connections": [{"alias": "shop", "kind": "shopify"}]});
    let def = parse_flow(&serde_json::to_vec(&f).unwrap()).unwrap();
    sim.run(m.flows.put_revision(def, &Actor::System)).unwrap();
    sim.run(m.flows.set_enabled(&fid(), true, &Actor::System))
        .unwrap();
    m.http.push(FakeOutcome::Stall);
    let eng = m.engine(1);
    let h = sim
        .run(eng.run_manual(&fid(), json!({}), RunMode::Live, Actor::System))
        .unwrap();
    let _ = sim.run_until_crash(eng.run_until_idle(), || !m.http.calls().is_empty());
    let ctx = sim.run(m.runs.load_context(h.id())).unwrap().unwrap();
    let text = dump(&ctx);
    assert!(!text.contains(CANARY), "{text}");
    assert!(!text.contains("zzzzzzzz"), "{text}");
    assert!(
        text.contains("<secret>"),
        "the scrubbed output is stored scrubbed"
    );
    assert_eq!(format!("{ctx:?}"), "RunContext(<redacted>)");
    assert_eq!(ctx.vars["scrubbed"], json!(["n"]));
    // Restart: the scrubbed output is not reused; a person decides.
    drop(eng);
    let eng2 = m.engine(2);
    let rep = sim.run(eng2.recover()).unwrap();
    assert_eq!((rep.interrupted, rep.resumed), (1, 0));
    sim.run(eng2.run_until_idle());
    assert_eq!(m.http.calls().len(), 1, "the call was not repeated");
    let all = sim.run(m.runs.list_runs(&RunFilter::new())).unwrap();
    assert_eq!(all[0].state, RunState::Interrupted);
    let audit = format!("{:?} {all:?}", m.runs.audit().list(&AuditFilter::new()));
    assert!(!audit.contains(CANARY));
}
