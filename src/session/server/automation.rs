//! Session-owned process supervision and generation credentials.
use std::collections::{HashMap, HashSet};
use std::sync::mpsc;

use super::deployments::PreparedDeployment;
use super::invocations::{CallCaller, CallRequest, CallTarget, Invocations, call_spec};
use super::{ClientId, LoopWake, SessionServer};
use crate::config::ExtensionAction;
use crate::control::{
    ActionInfo, ControlCommand, ControlErrorCode, ControlRequest, ControlResponse,
    SessionServiceState, SessionServiceStatus,
};
use crate::extension_runtime::protocol::{Launch, SpawnCwd};
use crate::extension_runtime::supervisor::{ProcessSpec, ServiceSpec, Supervisor, SupervisorEvent};

struct ActiveExtension {
    generation: u64,
    credential: String,
    services: Vec<SessionServiceStatus>,
    actions: Vec<ExtensionAction>,
    directory: std::path::PathBuf,
    platforms: Vec<String>,
    /// What its processes start with, or why the host's config could not supply it.
    settings: Result<String, String>,
}

pub(super) struct Automation {
    supervisor: Supervisor,
    events: mpsc::Receiver<SupervisorEvent>,
    extensions: HashMap<String, ActiveExtension>,
    callers: HashMap<ClientId, String>,
    invocations: Invocations,
}

impl Automation {
    pub fn new(wake: LoopWake) -> Self {
        let (sender, events) = mpsc::channel();
        let supervisor = Supervisor::start(move |event| {
            let _ = sender.send(event);
        });
        Self {
            supervisor,
            events,
            extensions: HashMap::new(),
            callers: HashMap::new(),
            invocations: Invocations::new(wake),
        }
    }

    pub fn reconcile(
        &mut self,
        prepared: Vec<PreparedDeployment>,
        instance: &str,
        session: &str,
    ) -> Vec<ClientId> {
        let keep: HashSet<_> = prepared.iter().map(|p| (&p.id, p.generation)).collect();
        let retired: Vec<_> = self
            .extensions
            .iter()
            .filter(|(id, active)| !keep.contains(&(id, active.generation)))
            .map(|(id, _)| id.clone())
            .collect();
        let mut revoked = HashSet::new();
        for id in retired {
            let active = self.extensions.remove(&id).expect("active extension");
            revoked.insert(active.credential);
            revoked.extend(self.invocations.retire_extension(&id, active.generation));
            for service in active.services {
                let _ = self.supervisor.stop_service(service.name);
            }
        }
        let clients = self
            .callers
            .iter()
            .filter(|(_, credential)| revoked.contains(*credential))
            .map(|(client, _)| *client)
            .collect();
        self.callers
            .retain(|_, credential| !revoked.contains(credential));
        for definition in prepared {
            if !self.extensions.contains_key(&definition.id) {
                self.start(definition, instance, session);
            }
        }
        clients
    }

    fn start(&mut self, definition: PreparedDeployment, instance: &str, session: &str) {
        let mut random = [0u8; 32];
        if let Err(error) = getrandom::fill(&mut random) {
            eprintln!("rozi: cannot issue session credential: {error}");
            return;
        }
        let credential = format!(
            "{}{instance}:{}",
            crate::extension_runtime::SESSION_CREDENTIAL_PREFIX,
            crate::extension_runtime::bundle::hex_digest(&random)
        );
        let services = match &definition.settings {
            Ok(settings) => {
                self.start_services(&definition, settings, &credential, instance, session)
            }
            // Started with the wrong settings is worse than stopped with a reason. The record still
            // takes this generation, so a later pass does not retry until a new one is due.
            Err(error) => definition
                .services
                .iter()
                .map(|service| SessionServiceStatus {
                    name: service.name.clone(),
                    state: SessionServiceState::Stopped,
                    pid: None,
                    reason: Some(format!("the host's config cannot be read: {error}")),
                })
                .collect(),
        };
        self.extensions.insert(
            definition.id,
            ActiveExtension {
                generation: definition.generation,
                credential,
                services,
                actions: definition.actions,
                directory: definition.directory,
                platforms: definition.platforms,
                settings: definition
                    .settings
                    .map_err(|error| format!("the host's config cannot be read: {error}")),
            },
        );
    }

    fn start_services(
        &mut self,
        definition: &PreparedDeployment,
        settings: &str,
        credential: &str,
        instance: &str,
        session: &str,
    ) -> Vec<SessionServiceStatus> {
        let mut services = Vec::new();
        for service in &definition.services {
            let mut env = service.env.clone();
            env.insert("ROZI_EXTENSION".into(), definition.id.clone());
            env.insert(
                crate::config::GENERATION_ENV.into(),
                definition.generation.to_string(),
            );
            env.insert(crate::config::SETTINGS_ENV.into(), settings.into());
            env.insert(crate::config::SESSION_NAME_ENV.into(), session.into());
            env.insert(
                crate::session::protocol::SESSION_INSTANCE_ENV.into(),
                instance.into(),
            );
            env.insert("ROZI_SERVICE".into(), service.name.clone());
            let result = self.supervisor.start_service(
                service.name.clone(),
                ServiceSpec {
                    process: ProcessSpec {
                        bundle_dir: definition.directory.clone(),
                        socket_path: Default::default(),
                        launch: Launch::from(&service.launch),
                        cwd: SpawnCwd::Bundle {
                            path: service.cwd.clone(),
                        },
                        env: env.into_iter().collect(),
                        credential: credential.to_string(),
                        platforms: definition.platforms.clone(),
                        capture: None,
                        unit: Some(format!("service.{}", service.name)),
                    },
                    restart: service.restart,
                },
            );
            services.push(SessionServiceStatus {
                name: service.name.clone(),
                state: if result.is_ok() {
                    SessionServiceState::Starting
                } else {
                    SessionServiceState::Stopped
                },
                pid: None,
                reason: result.err().map(|error| error.to_string()),
            });
        }
        services
    }

    pub fn poll(&mut self) {
        for event in self.events.try_iter() {
            let (name, state, pid, reason) = match event {
                SupervisorEvent::Spawned { name, pid } => {
                    (name, SessionServiceState::Running, Some(pid), None)
                }
                SupervisorEvent::RestartScheduled { name, detail, .. } => {
                    (name, SessionServiceState::Restarting, None, Some(detail))
                }
                SupervisorEvent::Stopped { name, detail, .. } => {
                    (name, SessionServiceState::Stopped, None, Some(detail))
                }
            };
            if let Some(service) = self
                .extensions
                .values_mut()
                .flat_map(|extension| &mut extension.services)
                .find(|service| service.name == name)
            {
                service.state = state;
                service.pid = pid;
                service.reason = reason;
            }
        }
    }

    /// The settings an extension is running with, if it is all running right now. A deployment of
    /// the same files with these settings would change nothing, so a service that has just exited
    /// has to count: reports are taken here because clients are served before the loop next polls,
    /// and a redeploy deciding on an older answer would leave that service stopped. A service
    /// exiting after this is one exiting after the deploy.
    pub fn settled_settings_now(&mut self, id: &str) -> Option<String> {
        self.poll();
        let extension = self.extensions.get(id)?;
        extension
            .services
            .iter()
            .all(|service| service.state == SessionServiceState::Running)
            .then(|| extension.settings.clone().ok())
            .flatten()
    }

    pub fn services(&self, id: &str) -> Vec<SessionServiceStatus> {
        self.extensions
            .get(id)
            .map_or_else(Vec::new, |extension| extension.services.clone())
    }

    fn authorize(
        &mut self,
        client_id: ClientId,
        request: &mut ControlRequest,
    ) -> Result<(), ControlResponse> {
        let Some(credential) = request.credential.as_ref() else {
            return Ok(());
        };
        if !credential.starts_with(crate::extension_runtime::SESSION_CREDENTIAL_PREFIX) {
            return Err(ControlResponse::error_with(
                ControlErrorCode::NotPermitted,
                "client-issued credentials are refused by session endpoints",
            ));
        }
        if !self
            .extensions
            .values()
            .any(|extension| &extension.credential == credential)
            && !self.invocations.knows_credential(credential)
        {
            return Err(ControlResponse::error_with(
                ControlErrorCode::ExtensionInactive,
                "session credential is retired or unknown",
            ));
        }
        if !session_worker_permitted(&request.command) {
            return Err(ControlResponse::error_with(
                ControlErrorCode::NotPermitted,
                "session processes cannot run this command",
            ));
        }
        self.callers.insert(client_id, credential.clone());
        request.extension = None;
        Ok(())
    }

    pub fn forget_client(&mut self, client: ClientId) {
        self.callers.remove(&client);
        self.invocations.abandon_client(client);
    }

    pub fn invocations(&self) -> &Invocations {
        &self.invocations
    }

    fn actions(&self) -> impl Iterator<Item = &ExtensionAction> {
        self.extensions
            .values()
            .flat_map(|extension| &extension.actions)
    }

    pub fn action_infos(&self) -> Vec<ActionInfo> {
        let mut actions: Vec<_> = self.actions().map(|action| action.info.clone()).collect();
        actions.sort_by(|a, b| a.id.cmp(&b.id));
        actions
    }

    /// The actions a person can run from a palette, which takes no arguments.
    pub fn palette_actions(&self) -> Vec<crate::control::PaletteAction> {
        let mut actions: Vec<_> = self
            .actions()
            .filter(|action| action.runs_without_arguments)
            .map(|action| crate::control::PaletteAction {
                id: action.info.id.clone(),
                title: action.info.title.clone(),
            })
            .collect();
        actions.sort_by(|a, b| a.id.cmp(&b.id));
        actions
    }

    pub fn invoke(
        &mut self,
        id: &str,
        request: CallRequest,
        instance: &str,
        session: &str,
    ) -> Option<ControlResponse> {
        let found = self.extensions.iter().find_map(|(extension, active)| {
            active
                .actions
                .iter()
                .find(|action| action.info.id == id)
                .map(|action| (extension, active, action))
        });
        let Some((extension, active, action)) = found else {
            return Some(ControlResponse::error_with(
                ControlErrorCode::ActionNotFound,
                format!("no deployed action `{id}`"),
            ));
        };
        let settings = match &active.settings {
            Ok(settings) => settings.clone(),
            Err(reason) => {
                return Some(ControlResponse::error_with(
                    ControlErrorCode::ActionFailed,
                    reason.clone(),
                ));
            }
        };
        let env = vec![
            ("ROZI_EXTENSION".to_string(), extension.clone()),
            (
                crate::config::GENERATION_ENV.to_string(),
                active.generation.to_string(),
            ),
            (crate::config::SETTINGS_ENV.to_string(), settings),
            (
                crate::config::SESSION_NAME_ENV.to_string(),
                session.to_string(),
            ),
            (
                crate::session::protocol::SESSION_INSTANCE_ENV.to_string(),
                instance.to_string(),
            ),
        ];
        let unit = format!(
            "action.{}",
            id.strip_prefix(extension.as_str())
                .and_then(|rest| rest.strip_prefix('.'))
                .unwrap_or(id)
        );
        let target = CallTarget {
            extension: extension.clone(),
            generation: active.generation,
            action: action.clone(),
            spec: call_spec(
                active.directory.clone(),
                active.platforms.clone(),
                &action.launch,
                env,
                unit,
            ),
        };
        self.invocations.start(target, request, instance)
    }

    /// Calls that ended: each answer with its caller, and the clients whose connections ended with
    /// the credential of a call they were made from.
    pub fn drain_invocations(&mut self) -> (Vec<(CallCaller, ControlResponse)>, Vec<ClientId>) {
        let mut answers = Vec::new();
        let mut revoked = HashSet::new();
        for ended in self.invocations.drain() {
            answers.push((ended.caller, ended.response));
            revoked.insert(ended.credential);
        }
        let departed = self
            .callers
            .iter()
            .filter(|(_, credential)| revoked.contains(*credential))
            .map(|(client, _)| *client)
            .collect();
        self.callers
            .retain(|_, credential| !revoked.contains(credential));
        (answers, departed)
    }
}

/// Every session-worker command also passes the session endpoint's exhaustive command gate.
fn session_worker_permitted(command: &ControlCommand) -> bool {
    match command {
        ControlCommand::Unknown => false,
        ControlCommand::Invoke { .. }
        | ControlCommand::InvocationList
        | ControlCommand::InvocationCancel { .. }
        | ControlCommand::ActionsList
        | ControlCommand::Context
        | ControlCommand::ListPanes
        | ControlCommand::LayoutGet { .. }
        | ControlCommand::LayoutSet { .. }
        | ControlCommand::PaneSet { .. }
        | ControlCommand::PaneMove { .. }
        | ControlCommand::PaneSwap { .. }
        | ControlCommand::PaneClose { .. }
        | ControlCommand::AgentsList
        | ControlCommand::AgentsAvailable
        | ControlCommand::AgentGet { .. }
        | ControlCommand::AgentResponse { .. }
        | ControlCommand::AgentResponses { .. }
        | ControlCommand::AgentRead { .. }
        | ControlCommand::AgentQuestion { .. }
        | ControlCommand::AgentAnswer { .. }
        | ControlCommand::AgentSeen { .. }
        | ControlCommand::Metrics
        | ControlCommand::ExtensionsStatus
        | ControlCommand::SendText { .. }
        | ControlCommand::SendKeys { .. }
        | ControlCommand::SendMouse { .. }
        | ControlCommand::NewPane { .. }
        | ControlCommand::CapturePane { .. }
        | ControlCommand::Subscribe { .. }
        | ControlCommand::PaneLogging { .. }
        | ControlCommand::Notify { .. }
        | ControlCommand::SetStatus { .. }
        | ControlCommand::AgentWait { .. }
        | ControlCommand::AgentPrompt { .. }
        | ControlCommand::AgentReport { .. }
        | ControlCommand::AgentRelease { .. }
        | ControlCommand::AgentSession { .. }
        | ControlCommand::RecordStart { .. }
        | ControlCommand::RecordStop { .. }
        | ControlCommand::RecordList
        | ControlCommand::RecordMark { .. }
        | ControlCommand::AgentAsk { .. }
        | ControlCommand::AgentReply { .. }
        | ControlCommand::AgentReplyLater { .. }
        | ControlCommand::AgentAwait { .. }
        | ControlCommand::AgentRequest { .. }
        | ControlCommand::AgentRequests { .. }
        | ControlCommand::AgentCancel { .. }
        | ControlCommand::AgentAttach { .. }
        | ControlCommand::AgentAttachCancel { .. } => true,
        ControlCommand::AgentSent { .. }
        | ControlCommand::Linked { .. }
        | ControlCommand::TransferPane { .. }
        | ControlCommand::AdoptPane { .. }
        | ControlCommand::ListAttachedPanes
        | ControlCommand::PaneReveal { .. }
        | ControlCommand::AgentsOverview
        | ControlCommand::AgentGo { .. }
        | ControlCommand::ExtensionRuntimeStatus
        | ControlCommand::PortsList
        | ControlCommand::PortsForward { .. }
        | ControlCommand::PortsClose { .. }
        | ControlCommand::ExtensionsDeploy { .. }
        | ControlCommand::ExtensionsUndeploy { .. }
        // Deployed automation never decides who a session is shared with.
        | ControlCommand::ShareGrant { .. }
        | ControlCommand::ShareRevoke { .. }
        | ControlCommand::ShareList
        | ControlCommand::Focus { .. }
        | ControlCommand::RunAction { .. }
        | ControlCommand::CaptureUi { .. }
        | ControlCommand::SwitchWorkspace { .. }
        | ControlCommand::MoveToWorkspace { .. }
        | ControlCommand::Popup { .. }
        | ControlCommand::Publish { .. }
        | ControlCommand::SidebarPublish { .. }
        | ControlCommand::MenuPublish { .. }
        | ControlCommand::CommandVisibility { .. }
        | ControlCommand::RecordUiStart { .. }
        | ControlCommand::RecordUiStop
        | ControlCommand::RecordUiMark { .. }
        | ControlCommand::Pick { .. }
        | ControlCommand::Prompt { .. } => false,
    }
}

impl Drop for Automation {
    fn drop(&mut self) {
        self.invocations.shut_down();
    }
}

impl SessionServer {
    pub(super) fn authorize_session_worker(
        &mut self,
        client_id: ClientId,
        request: &mut ControlRequest,
    ) -> Result<(), ControlResponse> {
        if request.credential.is_none() {
            return Ok(());
        }
        self.automation
            .as_mut()
            .ok_or_else(|| {
                ControlResponse::error_with(
                    ControlErrorCode::ExtensionInactive,
                    "no session credential is active",
                )
            })?
            .authorize(client_id, request)
    }

    pub(super) fn activate_deployments(&mut self, prepared: Vec<PreparedDeployment>) {
        // The supervisor wakes twenty times a second, so a session with nothing to supervise goes
        // without one.
        if prepared.is_empty() && self.automation.is_none() {
            return;
        }
        let wake = self.loop_wake();
        let automation = self.automation.get_or_insert_with(|| Automation::new(wake));
        let before = automation.palette_actions();
        let retired =
            automation.reconcile(prepared, &self.instance_id.to_string(), &self.session_name);
        let actions = automation.palette_actions();
        for client in retired {
            self.remove_client(client);
        }
        if actions != before {
            self.broadcast_control(&crate::session::protocol::ServerMessage::SessionActions {
                actions,
            });
        }
    }

    /// Stop every session process before returning, answer the calls that ended with them, and
    /// close the connections they held.
    pub(super) fn stop_automation(&mut self) {
        let Some(mut automation) = self.automation.take() else {
            return;
        };
        let clients: Vec<ClientId> = automation.callers.keys().copied().collect();
        let callers = automation.invocations.stop_all();
        let offered_actions = !automation.palette_actions().is_empty();
        drop(automation);
        for (client, reply) in callers {
            self.answer_held(
                client,
                &reply,
                ControlResponse::error_with(
                    ControlErrorCode::InvocationCancelled,
                    "the session's deployments restarted",
                ),
            );
        }
        for client in clients {
            self.remove_client(client);
        }
        if offered_actions {
            self.broadcast_control(&crate::session::protocol::ServerMessage::SessionActions {
                actions: Vec::new(),
            });
        }
    }

    /// Bring deployments back up under a new generation, as a restart of the server does.
    pub(super) fn restart_deployments(&mut self) {
        if !crate::session::naming::is_ephemeral_session_name(&self.session_name)
            && let Err(error) = self.ensure_deployment_worker(true)
        {
            eprintln!("rozi: session automation unavailable: {error}");
        }
    }
}

#[cfg(all(test, unix))]
mod tests {
    use super::*;
    use crate::extension_runtime::bundle::{Bundle, BundleFile};
    use crate::session::server::deployments::SessionDeployments;

    /// Nothing else polls between a service exiting and a redeploy being decided, because the
    /// server loop serves clients first.
    #[test]
    fn a_service_that_just_exited_is_not_settled_with_nothing_else_polling() {
        crate::test_support::isolate_user_dirs();
        let root = tempfile::tempdir().unwrap();
        let exit_now = root.path().join("exit-now");
        let bundle = Bundle::from_files(vec![
            BundleFile {
                path: "extension.toml".into(),
                executable: false,
                contents:
                    b"[extension]\nid = 'settle-test'\ntitle = 'Demo'\nversion = '1'\napi = 1\n\
                    [[services]]\nname = 'watch'\nexec = ['sh', './watch.sh']\n\
                    placement = 'session'\nrestart = 'never'\n"
                        .to_vec(),
            },
            BundleFile {
                path: "watch.sh".into(),
                executable: false,
                contents: format!(
                    "while [ ! -e '{}' ]; do sleep 0.01; done\n",
                    exit_now.display()
                )
                .into_bytes(),
            },
        ])
        .unwrap();
        let store = SessionDeployments::new("settle-test", Some(root.path().join("store")));
        let archive = bundle.archive();
        store
            .append(
                "settle-test",
                bundle.digest(),
                archive.len() as u64,
                0,
                &archive,
                true,
            )
            .unwrap();

        let mut automation = Automation::new(LoopWake::unobserved());
        automation.reconcile(store.prepare().unwrap(), "instance", "settle-test");
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(10);
        loop {
            automation.poll();
            if automation.services("settle-test")[0].state == SessionServiceState::Running {
                break;
            }
            assert!(std::time::Instant::now() < deadline, "it never ran");
            std::thread::sleep(std::time::Duration::from_millis(10));
        }
        assert!(automation.settled_settings_now("settle-test").is_some());

        std::fs::write(&exit_now, "").unwrap();
        while automation.settled_settings_now("settle-test").is_some() {
            assert!(
                std::time::Instant::now() < deadline,
                "a service that exited still reads as settled"
            );
            std::thread::sleep(std::time::Duration::from_millis(10));
        }
    }
}
