//! A replenishment belongs to one grant. Clones share a single flight and
//! never keep a database transaction open while waiting for the provider.
use super::{AccessToken, DriveService, Journal, Operation, PortError, UploadFailure};
use revolution_drive_domain::{AccountId, DriveItemId};
use std::collections::{HashSet, VecDeque};
use std::time::{Duration, Instant};

#[derive(Default)]
pub(super) struct Available {
    account: Option<AccountId>,
    ids: VecDeque<DriveItemId>,
    blocked: Option<(Instant, UploadFailure)>,
    failures: u32,
}

fn request_size(ready: usize, cached: usize, in_flight: usize) -> usize {
    ready
        .saturating_sub(cached)
        .saturating_sub(in_flight)
        .min(100)
}

impl AccessToken {
    pub(crate) async fn bind_create<
        F: std::future::Future<Output = Result<bool, PortError>> + Send,
    >(
        &self,
        drive: &impl DriveService,
        journal: &dyn Journal,
        operation: Operation,
        demand: usize,
        known: impl FnOnce(DriveItemId) -> F + Send,
    ) -> Result<Operation, PortError> {
        if self
            .owner()
            .is_some_and(|id| id != &operation.intent.account)
        {
            return Err(PortError::isolation());
        }
        journal.check_request(&operation.intent.account)?;
        if let Some(id) = &operation.planned {
            if known(id.clone()).await? {
                return Err(PortError::isolation());
            }
            self.check().await?;
            journal.check_request(&operation.intent.account)?;
            return Ok(operation);
        }
        if operation.attempts != 0 || operation.phase != "queued" || demand == 0 {
            return Err(PortError::isolation());
        }
        let mut available = self.ids.lock().await;
        self.check().await?;
        journal.check()?;
        let owner = &operation.intent.account;
        if available.account.as_ref().is_some_and(|id| id != owner) {
            return Err(PortError::isolation());
        }
        available.account = Some(owner.clone());
        if let Some((at, failure)) = available.blocked
            && at.elapsed() < Duration::from_secs(failure.delay)
        {
            return Err(PortError::new(failure));
        }
        // A refill succeeds only after an ID passes collision checks and the
        // independent binding commits. Cached IDs use the same failure budget.
        let flight = journal.begin_generation(owner)?;
        let result = async {
            if available.ids.is_empty() {
                let count = request_size(demand, 0, 0);
                let ids = drive.generate_ids(self, count).await?;
                if ids.len() != count
                    || ids.iter().collect::<HashSet<_>>().len() != count
                    || ids.iter().any(|id| !valid_id(id))
                {
                    return Err(PortError::isolation());
                }
                available.ids.extend(ids);
            }
            self.check().await?;
            journal.check_request(owner)?;
            let id = available.ids.pop_front().ok_or_else(PortError::isolation)?;
            if known(id.clone()).await? {
                return Err(PortError::isolation());
            }
            // Collision checks can await a queue-local inventory.
            self.check().await?;
            journal.check_request(owner)?;
            journal.bind(&operation, &id)
        }
        .await;
        match result {
            Ok(bound) => {
                if let Some(flight) = flight {
                    flight.report(None, false)?;
                }
                available.failures = 0;
                available.blocked = None;
                Ok(bound)
            }
            Err(error) => {
                available.ids.clear();
                available.failures = available.failures.saturating_add(1);
                let mut failure = error.upload_failure();
                let jitter = std::time::SystemTime::now()
                    .duration_since(std::time::UNIX_EPOCH)
                    .unwrap_or_default()
                    .subsec_nanos()
                    % 4;
                failure.delay = failure
                    .delay
                    .max((5u64 << available.failures.saturating_sub(1).min(5)) + u64::from(jitter));
                available.blocked = Some((Instant::now(), failure));
                if let Some(flight) = flight {
                    flight.report(Some(failure), error.is_project_limit())?;
                }
                Err(error)
            }
        }
    }
}
pub fn valid_id(id: &DriveItemId) -> bool {
    let value = id.as_str();
    !value.is_empty()
        && value.len() <= 1024
        && value
            .bytes()
            .all(|c| c.is_ascii_alphanumeric() || matches!(c, b'-' | b'_'))
}

#[test]
fn q01_exact_ready_batches_and_saturating_credit() {
    for total in [0, 1, 5, 30, 99, 100, 101, 500, 10_000usize] {
        let mut requests = vec![];
        let mut ready = total;
        while ready > 0 {
            let count = request_size(ready, 0, 0);
            requests.push(count);
            ready -= count;
        }
        assert_eq!(requests.len(), total.div_ceil(100));
        assert_eq!(requests.iter().sum::<usize>(), total);
        assert!(requests.iter().all(|n| (1..=100).contains(n)));
        if total == 101 {
            assert_eq!(requests, [100, 1])
        }
    }
    assert_eq!(request_size(31, 18, 8), 5);
    assert_eq!(request_size(4, 4, 50), 0);
}
