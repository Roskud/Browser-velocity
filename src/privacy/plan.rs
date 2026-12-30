//! Which request filters a view registers with the web engine, and when.
//!
//! The engine shows a request to the browser only if its address matches a
//! registered wildcard pattern; everything else stays inside the engine and
//! costs nothing. A pattern per listed host keeps it that way - but each
//! registration is a call into the engine of about a millisecond, and a
//! view that registered a few hundred of them while being created took
//! several times longer to appear (measured on Windows: about 130 ms without,
//! 500-650 ms with).
//!
//! So a view starts with a single catch-all pattern, which makes the filter
//! complete from its very first request at the price of showing every
//! request to the browser for a moment. The per-host patterns follow in
//! small portions while the browser is idle, and the catch-all pattern is
//! removed once they are all in place. At every instant the registered
//! patterns cover every listed host.

use std::collections::VecDeque;

/// The pattern that matches every request.
pub const CATCH_ALL: &str = "*";

/// One change to the patterns registered with the engine.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum FilterOp {
    Add(String),
    Remove(String),
}

/// The patterns that select requests to `domain` and its subdomains, on any
/// port. They are anchored at the start of the host name, so a host that
/// merely contains the domain's name (`socialmedia.net` for `media.net`) is
/// not shown to the browser. They may still match an unrelated address that
/// carries the domain elsewhere; whether a request is blocked is decided on
/// its parsed host, never by these.
pub fn patterns_for(domain: &str) -> [String; 2] {
    [format!("*://{domain}*"), format!("*://*.{domain}*")]
}

/// The registration state of one view.
#[derive(Debug, Default)]
pub struct FilterPlan {
    /// One domain per pair. Only an odd batch can leave a half-finished pair.
    pending: VecDeque<String>,
    second: Option<String>,
    /// The catch-all pattern is registered.
    catch_all: bool,
    /// The list is too long for a pattern per host: the catch-all pattern
    /// stays.
    catch_all_for_good: bool,
    /// Listed hosts covered so far (registered or pending).
    domains: usize,
    /// Above this many hosts the catch-all pattern is kept instead.
    max_domains: usize,
    /// Per-host patterns registered so far.
    registered: usize,
}

impl FilterPlan {
    /// Hosts listed later than this are registered at once rather than in
    /// portions (a rule or two typed by the user).
    const AT_ONCE: usize = 8;

    /// The plan of a new view and the operations to apply before its first
    /// request.
    pub fn new<'a>(
        domains: impl ExactSizeIterator<Item = &'a str>,
        max_domains: usize,
    ) -> (FilterPlan, Vec<FilterOp>) {
        let mut plan = FilterPlan {
            max_domains,
            ..FilterPlan::default()
        };
        let ops = plan.cover(domains);
        (plan, ops)
    }

    /// Hosts were added to the list: the operations to apply at once.
    pub fn add_domains<'a>(
        &mut self,
        domains: impl ExactSizeIterator<Item = &'a str>,
    ) -> Vec<FilterOp> {
        self.cover(domains)
    }

    fn cover<'a>(&mut self, domains: impl ExactSizeIterator<Item = &'a str>) -> Vec<FilterOp> {
        let added = domains.len();
        if added == 0 || self.catch_all_for_good {
            return Vec::new();
        }
        self.domains = self.domains.saturating_add(added);
        let mut ops = Vec::new();
        if self.domains > self.max_domains {
            // Too many for a pattern each.
            self.catch_all_for_good = true;
            self.pending = Default::default();
            self.second = None;
            if !self.catch_all {
                self.catch_all = true;
                ops.push(FilterOp::Add(CATCH_ALL.to_string()));
            }
            return ops;
        }

        if !self.catch_all && self.pending.is_empty() && added <= Self::AT_ONCE {
            ops.reserve(added * 2);
            // A few hosts and nothing in progress: no need for the detour.
            for pattern in domains.flat_map(patterns_for) {
                self.registered += 1;
                ops.push(FilterOp::Add(pattern));
            }
            return ops;
        }
        if !self.catch_all {
            self.catch_all = true;
            ops.push(FilterOp::Add(CATCH_ALL.to_string()));
        }
        self.pending.reserve(added);
        self.pending.extend(domains.map(str::to_owned));
        ops
    }

    /// Up to `budget` further operations, to be applied in order. The last
    /// one removes the catch-all pattern.
    pub fn next_ops(&mut self, budget: usize) -> Vec<FilterOp> {
        let extra = usize::from(self.catch_all && !self.catch_all_for_good);
        let remaining = self
            .pending
            .len()
            .saturating_mul(2)
            .saturating_add(usize::from(self.second.is_some()));
        let mut ops = Vec::with_capacity(budget.min(remaining).saturating_add(extra));
        while ops.len() < budget {
            let pattern = if let Some(second) = self.second.take() {
                second
            } else if let Some(domain) = self.pending.pop_front() {
                let [first, second] = patterns_for(&domain);
                self.second = Some(second);
                first
            } else {
                break;
            };
            self.registered += 1;
            ops.push(FilterOp::Add(pattern));
        }
        if self.pending.is_empty()
            && self.second.is_none()
            && self.catch_all
            && !self.catch_all_for_good
        {
            self.pending = VecDeque::new();
            self.catch_all = false;
            ops.push(FilterOp::Remove(CATCH_ALL.to_string()));
        }
        ops
    }

    /// Nothing is left to do.
    pub fn is_settled(&self) -> bool {
        self.pending.is_empty()
            && self.second.is_none()
            && (!self.catch_all || self.catch_all_for_good)
    }

    /// Does the browser currently see every request of the view?
    pub fn sees_everything(&self) -> bool {
        self.catch_all
    }

    /// Per-host patterns registered so far.
    pub fn registered(&self) -> usize {
        self.registered
    }

    /// Has any host been given to this plan yet?
    pub fn covers_anything(&self) -> bool {
        self.domains > 0
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn domains(n: usize) -> Vec<String> {
        (0..n).map(|i| format!("tracker{i}.example")).collect()
    }

    fn refs(list: &[String]) -> impl ExactSizeIterator<Item = &str> {
        list.iter().map(String::as_str)
    }

    /// Replays operations the way the engine would hold them.
    #[derive(Default)]
    struct Engine(Vec<String>);

    impl Engine {
        fn apply(&mut self, ops: &[FilterOp]) {
            for op in ops {
                match op {
                    FilterOp::Add(pattern) => self.0.push(pattern.clone()),
                    FilterOp::Remove(pattern) => {
                        let at = self
                            .0
                            .iter()
                            .position(|p| p == pattern)
                            .expect("removing a pattern that was never added");
                        self.0.remove(at);
                    }
                }
            }
        }

        /// Would a request to `host` be shown to the browser? (The engine's
        /// matching, reduced to what these patterns use.)
        fn sees(&self, host: &str) -> bool {
            let url = format!("https://{host}/x");
            self.0.iter().any(|pattern| {
                if pattern == CATCH_ALL {
                    return true;
                }
                // "*://{domain}*" or "*://*.{domain}*"
                let rest = pattern.strip_prefix("*://").unwrap();
                let rest = rest.strip_suffix('*').unwrap();
                match rest.strip_prefix("*.") {
                    Some(domain) => url
                        .split_once("://")
                        .is_some_and(|(_, after)| after.contains(&format!(".{domain}"))),
                    None => url
                        .split_once("://")
                        .is_some_and(|(_, after)| after.starts_with(rest)),
                }
            })
        }
    }

    #[test]
    fn odd_budget_keeps_both_patterns_and_removes_catch_all_last() {
        let list = domains(12);
        let (mut plan, first) = FilterPlan::new(refs(&list), 20);
        assert_eq!(first, [FilterOp::Add(CATCH_ALL.to_owned())]);
        let mut expected: Vec<_> = refs(&list)
            .flat_map(patterns_for)
            .map(FilterOp::Add)
            .collect();
        expected.push(FilterOp::Remove(CATCH_ALL.to_owned()));
        let mut actual = Vec::new();
        for _ in 0..list.len() * 2 {
            actual.extend(plan.next_ops(1));
        }
        assert_eq!(actual, expected);
        assert!(plan.is_settled());
        assert!(!plan.sees_everything());
    }

    #[test]
    fn patterns_are_anchored_at_the_host() {
        let mut engine = Engine::default();
        engine.apply(
            &patterns_for("media.net")
                .into_iter()
                .map(FilterOp::Add)
                .collect::<Vec<_>>(),
        );
        assert!(engine.sees("media.net"));
        assert!(engine.sees("static.media.net"));
        // A host that only contains the name is none of the browser's
        // business - it would cost that site a detour on every request.
        assert!(!engine.sees("socialmedia.net"));
        assert!(!engine.sees("example.org"));
    }

    #[test]
    fn every_listed_host_is_covered_at_every_step() {
        let list = domains(40);
        let (mut plan, first) = FilterPlan::new(refs(&list), 500);
        let mut engine = Engine::default();
        engine.apply(&first);
        // One call before the first request, however long the list.
        assert_eq!(first, vec![FilterOp::Add(CATCH_ALL.to_string())]);
        assert!(plan.sees_everything() && !plan.is_settled());

        let mut steps = 0;
        while !plan.is_settled() {
            for host in &list {
                assert!(engine.sees(host), "{host} uncovered after {steps} steps");
                assert!(engine.sees(&format!("cdn.{host}")));
            }
            let ops = plan.next_ops(16);
            assert!(!ops.is_empty() && ops.len() <= 17);
            engine.apply(&ops);
            steps += 1;
        }
        // 80 patterns in portions of 16.
        assert_eq!(steps, 5);
        assert_eq!(plan.registered(), 80);
        // Settled: listed hosts are still seen, the rest of the web is not.
        assert!(!plan.sees_everything());
        for host in &list {
            assert!(engine.sees(host));
        }
        assert!(!engine.sees("example.org"));
        assert!(plan.next_ops(16).is_empty());
    }

    #[test]
    fn a_long_list_keeps_the_catch_all_pattern() {
        let list = domains(600);
        let (mut plan, first) = FilterPlan::new(refs(&list), 500);
        assert_eq!(first, vec![FilterOp::Add(CATCH_ALL.to_string())]);
        assert!(plan.is_settled() && plan.sees_everything());
        assert!(plan.next_ops(16).is_empty());
        assert_eq!(plan.registered(), 0);
    }

    #[test]
    fn a_short_list_is_registered_directly() {
        let list = domains(3);
        let (plan, first) = FilterPlan::new(refs(&list), 500);
        assert_eq!(first.len(), 6);
        assert!(first
            .iter()
            .all(|op| matches!(op, FilterOp::Add(p) if p != CATCH_ALL)));
        assert!(plan.is_settled() && !plan.sees_everything() && plan.covers_anything());
    }

    #[test]
    fn an_empty_list_registers_nothing() {
        let (mut plan, first) = FilterPlan::new(refs(&[]), 500);
        assert!(first.is_empty());
        assert!(plan.is_settled() && !plan.sees_everything() && !plan.covers_anything());
        assert!(plan.next_ops(16).is_empty());
    }

    #[test]
    fn hosts_listed_later_are_covered_at_once() {
        let list = domains(10);
        let (mut plan, first) = FilterPlan::new(refs(&list), 500);
        let mut engine = Engine::default();
        engine.apply(&first);
        while !plan.is_settled() {
            engine.apply(&plan.next_ops(16));
        }
        // A rule typed by the user: registered directly.
        let late = vec!["late.example".to_string()];
        let ops = plan.add_domains(refs(&late));
        assert_eq!(ops.len(), 2);
        engine.apply(&ops);
        assert!(engine.sees("late.example") && plan.is_settled());
        assert!(!engine.sees("example.org"));

        // A whole list pasted at once: the detour again, never a gap.
        let many = (0..50)
            .map(|i| format!("pasted{i}.example"))
            .collect::<Vec<_>>();
        let ops = plan.add_domains(refs(&many));
        assert_eq!(ops, vec![FilterOp::Add(CATCH_ALL.to_string())]);
        engine.apply(&ops);
        assert!(engine.sees("pasted49.example") && !plan.is_settled());
        while !plan.is_settled() {
            engine.apply(&plan.next_ops(16));
            assert!(engine.sees("pasted49.example"));
        }
        assert!(!engine.sees("example.org"));
    }

    #[test]
    fn hosts_listed_while_the_first_portions_are_still_going_in() {
        let list = domains(20);
        let (mut plan, first) = FilterPlan::new(refs(&list), 500);
        let mut engine = Engine::default();
        engine.apply(&first);
        engine.apply(&plan.next_ops(8));
        let late = vec!["late.example".to_string()];
        // Nothing to do at once: the catch-all pattern is still there.
        assert!(plan.add_domains(refs(&late)).is_empty());
        assert!(engine.sees("late.example"));
        while !plan.is_settled() {
            engine.apply(&plan.next_ops(8));
        }
        assert!(engine.sees("late.example") && !engine.sees("example.org"));
    }

    #[test]
    fn growing_past_the_limit_switches_to_the_catch_all_for_good() {
        let list = domains(10);
        let (mut plan, first) = FilterPlan::new(refs(&list), 12);
        let mut engine = Engine::default();
        engine.apply(&first);
        while !plan.is_settled() {
            engine.apply(&plan.next_ops(16));
        }
        let more = (0..5)
            .map(|i| format!("more{i}.example"))
            .collect::<Vec<_>>();
        let ops = plan.add_domains(refs(&more));
        assert_eq!(ops, vec![FilterOp::Add(CATCH_ALL.to_string())]);
        engine.apply(&ops);
        assert!(plan.is_settled() && plan.sees_everything());
        assert!(engine.sees("more4.example"));
        // And nothing changes after that.
        assert!(plan.add_domains(refs(&more)).is_empty());
        assert!(plan.next_ops(16).is_empty());
    }

    #[test]
    fn zero_max_domains_keeps_catch_all_and_empty_updates_are_noops() {
        let list = domains(1);
        let (mut plan, first) = FilterPlan::new(refs(&list), 0);
        assert_eq!(first, vec![FilterOp::Add(CATCH_ALL.to_string())]);
        assert!(plan.is_settled() && plan.sees_everything());
        assert!(plan.add_domains(refs(&[])).is_empty());
        assert!(plan.add_domains(refs(&list)).is_empty());
        assert!(plan.next_ops(16).is_empty());
    }

    #[test]
    fn at_once_boundary_switches_from_direct_to_catch_all() {
        let eight = domains(FilterPlan::AT_ONCE);
        let (plan, ops) = FilterPlan::new(refs(&eight), 500);
        assert_eq!(ops.len(), FilterPlan::AT_ONCE * 2);
        assert!(plan.is_settled() && !plan.sees_everything());

        let nine = domains(FilterPlan::AT_ONCE + 1);
        let (mut plan, ops) = FilterPlan::new(refs(&nine), 500);
        assert_eq!(ops, vec![FilterOp::Add(CATCH_ALL.to_string())]);
        assert!(!plan.is_settled() && plan.sees_everything());
        // Zero budget leaves catch-all in place while patterns remain pending.
        assert!(plan.next_ops(0).is_empty());
        assert!(!plan.is_settled() && plan.sees_everything());
    }

    #[test]
    fn empty_batches_and_active_batch_overflow_keep_plan_consistent() {
        let hosts = vec![
            "alpha.example".to_string(),
            "alpha.example".to_string(),
            "beta.example".to_string(),
        ];
        // `FilterPlan` does not allocate a dedup set; callers supply unique
        // hosts, so each item yields its two wildcard patterns verbatim.
        let (mut plan, ops) = FilterPlan::new(refs(&hosts), 500);
        assert_eq!(ops.len(), 6);
        assert!(plan.is_settled() && !plan.sees_everything());
        assert!(plan.add_domains(refs(&[])).is_empty());
        assert_eq!(
            plan.add_domains(refs(&["gamma.example".to_string()])).len(),
            2
        );
        assert_eq!(plan.registered(), 8);

        // Overflowing past max_domains during an active batch drops pending immediately.
        let ten = domains(10);
        let (mut plan, first) = FilterPlan::new(refs(&ten), 12);
        assert_eq!(first, vec![FilterOp::Add(CATCH_ALL.to_string())]);
        assert!(!plan.is_settled());
        let overflow = domains(5);
        assert!(plan.add_domains(refs(&overflow)).is_empty());
        assert!(plan.is_settled() && plan.sees_everything());
        assert!(plan.next_ops(16).is_empty());
    }
}
