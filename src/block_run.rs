//! A `run` block, or a request sent once per value of a list, being sent from the app: one request at a time, each one's response
//! handlers done before the next goes out, as `reqtuitui run` sends them. A request that
//! fails doesn't stop those after it.

use std::collections::VecDeque;

use crate::models::ApiRequest;
use crate::reuse::Step;
use crate::value_lists::Turn;

/// The one block the app is sending.
#[derive(Debug, Clone)]
pub struct BlockRun {
    /// The id of the `run` block's own entry, or of the request sent over a list.
    pub block: String,
    pub name: String,
    /// The steps to come, each with which send of a list it is, from 0.
    waiting: VecDeque<(Step, usize)>,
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
            waiting: steps.into_iter().map(|step| (step, 0)).collect(),
            current: None,
            passed: 0,
            failed: vec![],
        }
    }

    /// `request`, whose first send has just been prepared, sent once for each of the `of`
    /// values of its lists.
    pub fn over_list(request: &ApiRequest, of: usize) -> Self {
        let mut run = Self::new(request, vec![]);
        run.current = Some((request.name.clone(), request.id.clone()));
        run.repeat(request, of);
        run
    }

    /// Makes the current step the first of `of` sends of `request`, the rest coming next.
    pub fn repeat(&mut self, request: &ApiRequest, of: usize) {
        let Some((name, _)) = self.current.as_mut() else {
            return;
        };
        let called = name.clone();
        let titled = |at| format!("{called} ({})", Turn { at, of });
        *name = titled(0);
        for at in (1..of).rev() {
            let step = Step {
                name: titled(at),
                request: Ok(request.clone()),
            };
            self.waiting.push_front((step, at));
        }
    }

    /// The next request to send, with which send of a list it is (from 0), now the current one, counting the steps before it that
    /// can't be sent as failed; `None` when none is left.
    pub fn next(&mut self) -> Option<(ApiRequest, usize)> {
        self.current = None;
        while let Some((step, at)) = self.waiting.pop_front() {
            match step.request {
                Ok(request) => {
                    self.current = Some((step.name, request.id.clone()));
                    return Some((request, at));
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
        assert_eq!(run.next().unwrap().0.id, "1.http#0");
        assert!(run.waits_for("1.http#0") && !run.waits_for("2.http#0"));
        run.finish(Ok(()));
        run.finish(Ok(()));
        assert!(!run.waits_for("1.http#0"));
        assert_eq!(run.next().unwrap().0.id, "2.http#0");
        run.finish(Err("refused".into()));
        assert!(run.next().is_none());
        assert_eq!(run.summary(), "❌ 'go': 1 of 3 passed; go > 0: gone");
    }

    fn sent(run: &mut BlockRun) -> Option<(String, usize)> {
        run.next().map(|(request, at)| (request.id, at))
    }

    #[test]
    fn a_list_is_sent_value_by_value_and_counted() {
        let mut run = BlockRun::over_list(&request(3), 3);
        assert_eq!(
            (run.block.as_str(), run.waits_for("3.http#0")),
            ("3.http#0", true)
        );
        run.finish(Ok(()));
        assert_eq!(sent(&mut run), Some(("3.http#0".into(), 1)));
        run.finish(Err("500".into()));
        assert_eq!(sent(&mut run), Some(("3.http#0".into(), 2)));
        run.finish(Ok(()));
        assert_eq!(sent(&mut run), None);
        assert_eq!(run.summary(), "❌ 'go': 2 of 3 passed; go (2 of 3): 500");
    }

    #[test]
    fn a_list_in_a_block_goes_out_whole_before_the_next_step() {
        let mut run = BlockRun::new(&request(9), vec![step(1, true), step(2, true)]);
        run.repeat(&request(7), 5);
        assert_eq!(
            sent(&mut run),
            Some(("1.http#0".into(), 0)),
            "nothing was current"
        );
        run.repeat(&request(1), 2);
        run.finish(Err("no".into()));
        assert_eq!(sent(&mut run), Some(("1.http#0".into(), 1)));
        run.finish(Ok(()));
        assert_eq!(sent(&mut run), Some(("2.http#0".into(), 0)));
        run.finish(Ok(()));
        assert_eq!(run.summary(), "❌ 'go': 2 of 3 passed; go > 1 (1 of 2): no");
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
