use rozi::AppRoot;
use rozi::config::{ServiceConfig, ServiceLaunch, ServiceRestart};
use std::collections::BTreeMap;
use std::time::{Duration, Instant};
use tui_lipan::TestBackend;

fn wait_for_service_exit(backend: &mut TestBackend<AppRoot>) {
    rozi::test_support::wait_for_command_link(backend);
    assert_eq!(backend.state().services.running.len(), 1);
    let deadline = Instant::now() + Duration::from_secs(10);
    while !backend.state().services.running.is_empty() {
        assert!(Instant::now() < deadline, "service exit was not observed");
        // The child runs in real time. The supervisor ticks on the backend's virtual clock.
        backend
            .settle(Duration::from_millis(10))
            .expect("pump service events");
        backend.advance(Duration::from_secs(1));
        backend.pump().expect("process service tick");
    }
}

#[test]
fn services_spawn_on_ready_and_terminate_on_exit() {
    rozi::test_support::on_large_stack(|| {
        rozi::test_support::isolate_user_dirs();
        let mut backend = TestBackend::new(AppRoot::default());
        backend.state_mut().config.services = vec![ServiceConfig {
            name: "test-service".to_string(),
            launch: ServiceLaunch::Shell(
                if cfg!(windows) {
                    "ping 127.0.0.1 -n 10"
                } else {
                    "sleep 10"
                }
                .to_string(),
            ),
            cwd: None,
            restart: ServiceRestart::Never,
            env: BTreeMap::new(),
        }];

        rozi::test_support::wait_for_command_link(&mut backend);

        assert_eq!(backend.state().services.running.len(), 1);
        assert!(
            backend
                .state()
                .services
                .running
                .contains_key("test-service")
        );

        backend
            .dispatch(rozi::Msg::ServicesTick {
                epoch: backend.state().services.epoch,
            })
            .expect("dispatch tick");
        assert_eq!(backend.state().services.running.len(), 1);

        backend
            .dispatch(rozi::Msg::Hangup)
            .expect("dispatch hangup");
        assert_eq!(backend.state().services.running.len(), 0);
    });
}

#[test]
fn service_with_never_restart_goes_dormant_on_exit() {
    rozi::test_support::on_large_stack(|| {
        rozi::test_support::isolate_user_dirs();
        let mut backend = TestBackend::new(AppRoot::default());
        backend.state_mut().config.services = vec![ServiceConfig {
            name: "fast-exit".to_string(),
            launch: ServiceLaunch::Shell(
                if cfg!(windows) {
                    "cmd /c exit 0"
                } else {
                    "true"
                }
                .to_string(),
            ),
            cwd: None,
            restart: ServiceRestart::Never,
            env: BTreeMap::new(),
        }];

        wait_for_service_exit(&mut backend);

        assert_eq!(backend.state().services.running.len(), 0);
        assert_eq!(backend.state().services.dormant.len(), 1);
        assert!(backend.state().services.dormant.contains_key("fast-exit"));
    });
}

#[test]
fn service_with_on_failure_restarts_on_error() {
    rozi::test_support::on_large_stack(|| {
        rozi::test_support::isolate_user_dirs();
        let mut backend = TestBackend::new(AppRoot::default());
        backend.state_mut().config.services = vec![ServiceConfig {
            name: "failing-service".to_string(),
            launch: ServiceLaunch::Shell(
                if cfg!(windows) {
                    "cmd /c exit 1"
                } else {
                    "false"
                }
                .to_string(),
            ),
            cwd: None,
            restart: ServiceRestart::OnFailure,
            env: BTreeMap::new(),
        }];

        wait_for_service_exit(&mut backend);

        assert_eq!(backend.state().services.running.len(), 0);
        assert_eq!(backend.state().services.pending.len(), 1);
        assert!(
            backend
                .state()
                .services
                .pending
                .contains_key("failing-service")
        );
        assert_eq!(
            backend.state().services.pending["failing-service"].consecutive_failures,
            1
        );
    });
}
