//! A `run` block being sent from the app: one request at a time, each one's response
//! handlers done before the next goes out, as `reqtuitui run` sends them. A request that
//! fails doesn't stop those after it.

use std::collections::VecDeque;

use crate::models::ApiRequest;
use crate::reuse::Step;

/// The one block the app is sending.
#[derive(Debug, Clone)]
pub struct BlockRun {
    /// The id of the `run` block's own entry.
    pub block: String,
    name: String,
    waiting: VecDeque<Step>,
    /// The name and request id of the step sent and not finished.
    current: Option<(String, String)>,
    passed: usize,
    /// Each step that failed: its name, and why.
    failed: Vec<(String, String)>,
}

impl BlockRun {
    /// The block `block`, about to send `steps`.
    pub fn new(block: &ApiRequest, steps: Vec<Step>) -> Self {
        Self {
            block: block.id.clone(),
            name: block.name.clone(),
            waiting: steps.into(),
            current: None,
            passed: 0,
            failed: vec![],
        }
    }

    /// The next request to send, now the current one, counting the steps before it that
    /// can't be sent as failed; `None` when none is left.
    pub fn next(&mut self) -> Option<ApiRequest> {
        self.current = None;
        while let Some(step) = self.waiting.pop_front() {
            match step.request {
                Ok(request) => {
                    self.current = Some((step.name, request.id.clone()));
                    return Some(request);
                }
                Err(why) => self.failed.push((step.name, why)),
            }
        }
        None
    }

    /// Whether request `id` is the one it waits for.
    pub fn waits_for(&self, id: &str) -> bool {
        matches!(&self.current, Some((_, current)) if current == id)
    }

    /// Counts the current request as passed, or failed for the reason given.
    pub fn finish(&mut self, result: Result<(), String>) {
        let Some((name, _)) = self.current.take() else {
            return;
        };
        match result {
            Ok(()) => self.passed += 1,
            Err(why) => self.failed.push((name, why)),
        }
    }

    /// The status line once every request is done.
    pub fn summary(&self) -> String {
        let all = self.passed + self.failed.len();
        let counted = format!("'{}': {} of {all} passed", self.name, self.passed);
        match self.failed.first() {
            None => format!("✅ {counted}"),
            Some((name, why)) => format!("❌ {counted}; {name}: {why}"),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use proptest::prelude::*;

    fn request(i: usize) -> ApiRequest {
        let text = "### go\nGET /\n";
        let request = crate::run::requests(&format!("{i}.http"), text)[0]
            .1
            .clone();
        request.unwrap()
    }

    fn step(i: usize, sendable: bool) -> Step {
        Step {
            name: format!("go > {i}"),
            request: match sendable {
                true => Ok(request(i)),
                false => Err("gone".into()),
            },
        }
    }

    #[test]
    fn it_sends_one_at_a_time_and_a_failure_stops_nothing() {
        let steps = vec![step(0, false), step(1, true), step(2, true)];
        let mut run = BlockRun::new(&request(9), steps);
        assert_eq!(run.block, "9.http#0");
        assert!(!run.waits_for("1.http#0"));
        assert_eq!(run.next().unwrap().id, "1.http#0");
        assert!(run.waits_for("1.http#0") && !run.waits_for("2.http#0"));
        run.finish(Ok(()));
        run.finish(Ok(()));
        assert!(!run.waits_for("1.http#0"));
        assert_eq!(run.next().unwrap().id, "2.http#0");
        run.finish(Err("refused".into()));
        assert!(run.next().is_none());
        assert_eq!(run.summary(), "❌ 'go': 1 of 3 passed; go > 0: gone");
    }

    proptest! {
        /// Every step is counted once, and only a run with no failure is a pass.
        #[test]
        fn every_step_is_counted(steps in prop::collection::vec((any::<bool>(), any::<bool>()), 0..6)) {
            let waiting = steps.iter().enumerate().map(|(i, s)| step(i, s.0)).collect();
            let mut run = BlockRun::new(&request(9), waiting);
            let mut results = steps.iter().filter(|s| s.0).map(|s| s.1);
            while run.next().is_some() {
                run.finish(if results.next().unwrap() { Ok(()) } else { Err("no".into()) });
            }
            let passed = steps.iter().filter(|(sent, ok)| *sent && *ok).count();
            let counted = format!("'go': {passed} of {} passed", steps.len());
            prop_assert!(run.summary().contains(&counted), "{}", run.summary());
            prop_assert_eq!(run.summary().starts_with('✅'), passed == steps.len());
        }
    }
}
