//! One check per foreground transition or burst of renderer activity.
//! Hidden and idle windows wait for a signal without arming a timer.
use crate::supervisor::{
    HeartbeatMonitor, HeartbeatOutcome, generate_random_hex, probe_http_readiness,
};
use std::net::SocketAddr;
use std::time::SystemTime;
use tokio::sync::watch;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Mode {
    Hidden,
    Idle,
    Armed,
}

#[derive(Clone)]
pub(crate) struct Demand(watch::Sender<Mode>);

impl Default for Demand {
    fn default() -> Self {
        Self(watch::channel(Mode::Hidden).0)
    }
}

impl Demand {
    pub(crate) fn set_visible(&self, visible: bool) {
        self.0
            .send_replace(if visible { Mode::Armed } else { Mode::Hidden });
    }

    fn transition(&self, from: Mode, to: Mode) {
        self.0.send_if_modified(|mode| {
            if *mode != from {
                return false;
            }
            *mode = to;
            true
        });
    }

    pub(crate) fn activity(&self) {
        self.transition(Mode::Idle, Mode::Armed);
    }

    #[cfg(any(windows, test))]
    pub(crate) fn power_resume(&self) {
        // Even Armed -> Armed must cancel a probe started before sleep.
        self.0.send_modify(|mode| {
            if *mode != Mode::Hidden {
                *mode = Mode::Armed;
            }
        });
    }

    pub(super) async fn until_hung(
        &self,
        mut monitor: HeartbeatMonitor,
        address: Option<SocketAddr>,
        secret: String,
    ) {
        let Some(address) = address else {
            return std::future::pending().await;
        };
        let mut state = self.0.subscribe();
        'demand: loop {
            if state.wait_for(|mode| *mode == Mode::Armed).await.is_err() {
                return std::future::pending().await;
            }
            // Only consecutive retries within this foreground interval count.
            monitor.reset();
            loop {
                let delay = monitor.next_delay();
                let timeout = monitor.probe_timeout();
                let started = SystemTime::now();
                let probe = async {
                    tokio::time::sleep_until(tokio::time::Instant::now() + delay).await;
                    probe_http_readiness(address, &secret, &generate_random_hex(16), timeout)
                        .await
                        .unwrap_or(false)
                };
                let ok = tokio::select! {
                    biased;
                    _ = state.changed() => continue 'demand,
                    ok = probe => ok,
                };
                if state.has_changed().unwrap_or(true) {
                    continue 'demand;
                }
                // A full probe timeout is a miss. Only excess wall time
                // indicates a potential sleep/wake discontinuity.
                let gap = started.elapsed().map_or(u64::MAX, |elapsed| {
                    elapsed.saturating_sub(delay + timeout).as_secs()
                });
                match monitor.record_tick(ok, gap) {
                    HeartbeatOutcome::Healthy => {
                        self.transition(Mode::Armed, Mode::Idle);
                        continue 'demand;
                    }
                    HeartbeatOutcome::Hung { .. } => return,
                    HeartbeatOutcome::SleepWakeReset | HeartbeatOutcome::Missed { .. } => {}
                }
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::supervisor::HeartbeatConfig;
    use std::time::Duration;

    #[test]
    fn power_resume_restarts_even_an_armed_probe_and_preserves_hidden() {
        let demand = Demand::default();
        demand.power_resume();
        assert_eq!(*demand.0.borrow(), Mode::Hidden);
        demand.set_visible(true);
        let watch = demand.0.subscribe();
        demand.power_resume();
        assert!(matches!(watch.has_changed(), Ok(true)));
        demand.transition(Mode::Armed, Mode::Idle);
        demand.power_resume();
        assert_eq!(*demand.0.borrow(), Mode::Armed);
    }

    #[test]
    fn hidden_and_idle_are_disarmed_and_activity_coalesces() {
        let demand = Demand::default();
        demand.activity();
        assert_eq!(*demand.0.borrow(), Mode::Hidden);
        demand.set_visible(true);
        let check = demand.0.subscribe();
        demand.activity();
        assert!(matches!(check.has_changed(), Ok(false)));
        demand.transition(Mode::Armed, Mode::Idle);
        assert_eq!(*check.borrow(), Mode::Idle);
        demand.activity();
        assert_eq!(*check.borrow(), Mode::Armed);
        demand.set_visible(false);
        demand.transition(Mode::Armed, Mode::Idle);
        assert_eq!(*check.borrow(), Mode::Hidden);
    }

    #[tokio::test]
    async fn power_resume_discards_pre_sleep_miss_and_in_flight_probe()
    -> Result<(), Box<dyn std::error::Error>> {
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await?;
        let demand = Demand::default();
        demand.set_visible(true);
        let monitor = HeartbeatMonitor::new(HeartbeatConfig {
            interval_secs: 0,
            retry_secs: 0,
            max_consecutive_misses: 2,
            ..Default::default()
        });
        let health = demand.until_hung(monitor, Some(listener.local_addr()?), String::new());
        tokio::pin!(health);
        let server = async {
            drop(listener.accept().await?);
            let (_pre_sleep, _) = listener.accept().await?;
            demand.power_resume();
            drop(listener.accept().await?);
            // A stale miss would mark the backend hung before this retry.
            drop(listener.accept().await?);
            Ok::<_, std::io::Error>(())
        };
        tokio::select! {
            result = tokio::time::timeout(Duration::from_secs(5), server) => result??,
            () = &mut health => return Err("pre-sleep misses counted after wake".into()),
        }
        tokio::time::timeout(Duration::from_secs(5), health).await?;
        Ok(())
    }

    #[tokio::test]
    async fn authenticated_response_disarms_the_deadline() -> Result<(), Box<dyn std::error::Error>>
    {
        use crate::supervisor::{compute_readiness_hmac, generate_bootstrap_secret_hex};
        use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader};

        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await?;
        let address = listener.local_addr()?;
        let demand = Demand::default();
        demand.set_visible(true);
        let mut state = demand.0.subscribe();
        let monitor = HeartbeatMonitor::new(HeartbeatConfig {
            interval_secs: 0,
            ..Default::default()
        });
        let secret = generate_bootstrap_secret_hex();
        let server = async {
            let (socket, _) = listener.accept().await?;
            let mut input = BufReader::new(socket);
            let mut request = String::new();
            while !request.ends_with("\r\n\r\n") && request.len() < 4096 {
                if input.read_line(&mut request).await? == 0 {
                    break;
                }
            }
            let challenge = request
                .split_once("?challenge=")
                .and_then(|(_, tail)| tail.split_whitespace().next())
                .ok_or("missing readiness challenge")?;
            let proof = compute_readiness_hmac(&secret, challenge)?;
            let body = format!(r#"{{"proof":"{proof}"}}"#);
            let response = format!(
                "HTTP/1.1 200 OK\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
                body.len()
            );
            input.get_mut().write_all(response.as_bytes()).await?;
            drop(input);
            state.changed().await?;
            assert_eq!(*state.borrow(), Mode::Idle);
            Ok::<_, Box<dyn std::error::Error>>(())
        };
        tokio::select! {
            result = tokio::time::timeout(Duration::from_secs(5), server) => result?,
            () = demand.until_hung(monitor, Some(address), secret.clone()) => Err("healthy generation marked hung".into()),
        }
    }

    #[tokio::test]
    async fn repeated_failed_probes_report_a_hung_generation()
    -> Result<(), tokio::time::error::Elapsed> {
        let demand = Demand::default();
        let monitor = HeartbeatMonitor::new(HeartbeatConfig {
            interval_secs: 0,
            retry_secs: 0,
            timeout_secs: 0,
            ..Default::default()
        });
        demand.set_visible(true);
        let address = SocketAddr::from(([127, 0, 0, 1], 0));
        tokio::time::timeout(
            Duration::from_secs(2),
            demand.until_hung(monitor, Some(address), String::new()),
        )
        .await
    }
}
