//! Deterministic in-process peer for assistant and adapter-facing tests.

use super::link::{
    AgentError, AgentInfo, AgentLink, Inbound, Launch, NewSession, Outbound, PermissionOption,
    PermissionOptionKind, PermissionRequest, PermissionResult, PromptStop, RequestHandle,
    SessionId, SessionUpdate,
};
use std::collections::VecDeque;
use std::time::Duration;

#[derive(Debug)]
struct QueuedRequest {
    request: Outbound,
    control: bool,
}

/// A scriptable, deterministic `AgentLink`.
///
/// A prompt emits a response chunk and then `PromptFinished`, unless `with_permission` is set. In that case it emits a
/// response chunk and `NeedsReply`, pauses with no further output, and finishes only after the matching reply or a
/// cancellation. Commands are processed FIFO; their resulting events preserve that order. Data and control requests
/// have separate capacities so a full prompt queue cannot consume reply/cancel/stop slots.
#[derive(Debug)]
pub struct ScriptedLink {
    requests: VecDeque<QueuedRequest>,
    events: VecDeque<Inbound>,
    replies: Vec<(RequestHandle, PermissionResult)>,
    data_capacity: usize,
    control_capacity: usize,
    pending_turn: Option<SessionId>,
    pending_permission: Option<RequestHandle>,
    permission: Option<PermissionRequest>,
    response: String,
    /// What a loaded session replays before it opens.
    history: Vec<SessionUpdate>,
    /// Refuse every load, as an agent that no longer has the session does.
    fail_load: bool,
    /// Whether it says it takes pictures in a prompt.
    pictures: bool,
    /// Whether it says it closes sessions on request.
    closes: bool,
    next_session: u64,
    next_request: u64,
    started: bool,
    stop_requested: bool,
    stopped: bool,
}

impl Default for ScriptedLink {
    fn default() -> Self {
        Self::new()
    }
}

impl ScriptedLink {
    /// A peer that completes each text prompt with a short response.
    pub fn new() -> Self {
        Self {
            requests: VecDeque::new(),
            events: VecDeque::new(),
            replies: Vec::new(),
            data_capacity: 64,
            control_capacity: 8,
            pending_turn: None,
            pending_permission: None,
            permission: None,
            response: "scripted response".into(),
            history: Vec::new(),
            fail_load: false,
            pictures: true,
            closes: true,
            next_session: 0,
            next_request: 1,
            started: false,
            stop_requested: false,
            stopped: false,
        }
    }

    /// Set the text chunk emitted by the next completed prompt.
    pub fn with_response(mut self, response: impl Into<String>) -> Self {
        self.response = response.into();
        self
    }

    /// The updates a loaded session replays before it opens.
    pub fn with_history(mut self, history: Vec<SessionUpdate>) -> Self {
        self.history = history;
        self
    }

    /// Say at start that pictures are not taken in a prompt.
    pub fn without_pictures(mut self) -> Self {
        self.pictures = false;
        self
    }

    /// Say at start that sessions cannot be closed.
    pub fn without_close(mut self) -> Self {
        self.closes = false;
        self
    }

    /// Refuse every attempt to load a session.
    pub fn with_load_failure(mut self) -> Self {
        self.fail_load = true;
        self
    }

    /// Make each prompt wait for this permission reply before it completes.
    pub fn with_permission(mut self, permission: PermissionRequest) -> Self {
        self.permission = Some(permission);
        self
    }

    /// Set independent data and control queue capacities for saturation tests.
    pub fn with_capacities(mut self, data: usize, control: usize) -> Self {
        self.data_capacity = data;
        self.control_capacity = control;
        self
    }

    /// Permission answers received by the scripted peer, in arrival order.
    pub fn replies(&self) -> &[(RequestHandle, PermissionResult)] {
        &self.replies
    }

    /// Whether the peer has completed its shutdown.
    pub fn is_stopped(&self) -> bool {
        self.stopped
    }

    fn is_control(request: &Outbound) -> bool {
        matches!(
            request,
            Outbound::Cancel { .. } | Outbound::Reply { .. } | Outbound::Stop
        )
    }

    fn queue_len(&self, control: bool) -> usize {
        self.requests
            .iter()
            .filter(|queued| queued.control == control)
            .count()
    }

    fn exit_peer(&mut self) {
        if self.stopped {
            return;
        }
        if let Some(request) = self.pending_permission.take() {
            self.replies.push((request, PermissionResult::Cancelled));
        }
        if let Some(session) = self.pending_turn.take() {
            self.events.push_back(Inbound::PromptFinished {
                session,
                stop: PromptStop::Cancelled,
            });
        }
        self.stopped = true;
        self.events.push_back(Inbound::Exited { code: Some(0) });
    }

    fn process_requests(&mut self) {
        while let Some(queued) = self.requests.pop_front() {
            match queued.request {
                Outbound::Start(_launch) => {
                    if self.started {
                        self.events
                            .push_back(Inbound::Failed(AgentError::InvalidState(
                                "already started",
                            )));
                    } else {
                        self.started = true;
                        self.events.push_back(Inbound::Initialized(AgentInfo {
                            protocol_version: 1,
                            name: Some("scripted".into()),
                            version: Some("test".into()),
                            images: self.pictures,
                            closes_sessions: self.closes,
                        }));
                    }
                }
                Outbound::NewSession(NewSession {
                    local_id, restore, ..
                }) => {
                    if !self.started || self.stopped {
                        self.events
                            .push_back(Inbound::Failed(AgentError::InvalidState(
                                "session opened before start",
                            )));
                    } else if let Some(remote_id) = restore {
                        if self.fail_load {
                            self.events.push_back(Inbound::LoadFailed { local_id });
                        } else {
                            // What a real agent does: replay the history, then answer.
                            for update in self.history.clone() {
                                self.events.push_back(Inbound::Update {
                                    session: local_id,
                                    update,
                                });
                            }
                            self.events.push_back(Inbound::SessionOpened {
                                local_id,
                                remote_id,
                            });
                        }
                    } else {
                        self.next_session = self.next_session.saturating_add(1);
                        self.events.push_back(Inbound::SessionOpened {
                            local_id,
                            remote_id: format!("scripted-{}", self.next_session),
                        });
                    }
                }
                // A settings change has nothing to answer: the scripted agent takes any setting.
                Outbound::Configure { .. } => {}
                Outbound::Prompt { session, .. } => {
                    if !self.started || self.stopped {
                        self.events
                            .push_back(Inbound::Failed(AgentError::InvalidState(
                                "prompt before start",
                            )));
                    } else if self.pending_turn.is_some() {
                        self.events.push_back(Inbound::Failed(AgentError::Busy));
                    } else {
                        self.pending_turn = Some(session);
                        self.events.push_back(Inbound::Update {
                            session,
                            update: SessionUpdate::AgentMessageChunk {
                                message_id: None,
                                text: self.response.clone(),
                            },
                        });
                        if let Some(permission) = self.permission.clone() {
                            let request = RequestHandle::new(0, self.next_request);
                            self.next_request = self.next_request.saturating_add(1);
                            self.pending_permission = Some(request);
                            self.events.push_back(Inbound::NeedsReply {
                                session,
                                request,
                                permission,
                            });
                        } else {
                            self.pending_turn = None;
                            self.events.push_back(Inbound::PromptFinished {
                                session,
                                stop: PromptStop::EndTurn,
                            });
                        }
                    }
                }
                Outbound::Reply { request, result } => {
                    if self.pending_permission == Some(request) {
                        self.pending_permission = None;
                        self.replies.push((request, result.clone()));
                        if let Some(session) = self.pending_turn.take() {
                            match result {
                                PermissionResult::Selected { .. } => {
                                    self.events.push_back(Inbound::Update {
                                        session,
                                        update: SessionUpdate::AgentMessageChunk {
                                            message_id: None,
                                            text: "permission answered".into(),
                                        },
                                    });
                                    self.events.push_back(Inbound::PromptFinished {
                                        session,
                                        stop: PromptStop::EndTurn,
                                    });
                                }
                                PermissionResult::Cancelled => {
                                    self.events.push_back(Inbound::PromptFinished {
                                        session,
                                        stop: PromptStop::Cancelled,
                                    });
                                }
                            }
                        }
                    } else {
                        self.events
                            .push_back(Inbound::Failed(AgentError::InvalidState(
                                "unknown permission request",
                            )));
                    }
                }
                Outbound::Cancel { session } => {
                    if self.pending_turn == Some(session) {
                        if let Some(request) = self.pending_permission.take() {
                            self.replies.push((request, PermissionResult::Cancelled));
                        }
                        self.pending_turn = None;
                        self.events.push_back(Inbound::PromptFinished {
                            session,
                            stop: PromptStop::Cancelled,
                        });
                    }
                }
                Outbound::CloseSession { session } => {
                    if self.closes && self.pending_turn != Some(session) {
                        // Closed: nothing more to say, and the peer keeps no state of a session.
                    } else {
                        self.events
                            .push_back(Inbound::Failed(AgentError::InvalidState(
                                "the session cannot be closed",
                            )));
                    }
                }
                Outbound::Stop => self.exit_peer(),
            }
        }
    }
}

impl AgentLink for ScriptedLink {
    fn request(&mut self, request: Outbound) -> Result<(), AgentError> {
        if self.stopped || self.stop_requested {
            if matches!(request, Outbound::Stop) {
                return Ok(());
            }
            return Err(AgentError::Stopped);
        }
        let control = Self::is_control(&request);
        let (used, capacity) = if control {
            (self.queue_len(true), self.control_capacity)
        } else {
            (self.queue_len(false), self.data_capacity)
        };
        if used >= capacity {
            return Err(AgentError::Busy);
        }
        if matches!(request, Outbound::Stop) {
            self.stop_requested = true;
        }
        self.requests.push_back(QueuedRequest { request, control });
        Ok(())
    }

    fn poll(&mut self, max: usize) -> Vec<Inbound> {
        self.process_requests();
        (0..max).filter_map(|_| self.events.pop_front()).collect()
    }

    fn shutdown(&mut self, _budget: Duration) {
        if self.stopped {
            return;
        }
        self.process_requests();
        self.exit_peer();
    }
}

/// A reusable permission request for fixture cases.
pub fn allow_or_reject_permission(title: impl Into<String>) -> PermissionRequest {
    PermissionRequest {
        title: title.into(),
        details: Vec::new(),
        reviewable: true,
        options: vec![
            PermissionOption {
                id: "allow-once".into(),
                name: "Allow once".into(),
                kind: PermissionOptionKind::AllowOnce,
            },
            PermissionOption {
                id: "reject-once".into(),
                name: "Reject".into(),
                kind: PermissionOptionKind::RejectOnce,
            },
        ],
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn absolute_path(name: &str) -> std::path::PathBuf {
        let root = if cfg!(windows) {
            "C:/agent-fixture"
        } else {
            "/agent-fixture"
        };
        std::path::Path::new(root).join(name)
    }

    fn launch() -> Launch {
        Launch {
            program: absolute_path("agent"),
            args: vec!["stdio".into()],
            cwd: absolute_path("workspace"),
        }
    }

    fn open(link: &mut ScriptedLink, session: SessionId) {
        link.request(Outbound::Start(launch())).unwrap();
        link.request(Outbound::NewSession(NewSession {
            local_id: session,
            cwd: absolute_path("workspace"),
            mcp_servers: Vec::new(),
            model: None,
            effort: None,
            mode: None,
            directories: Vec::new(),
            restore: None,
        }))
        .unwrap();
        let events = link.poll(8);
        assert!(matches!(
            events.as_slice(),
            [Inbound::Initialized(_), Inbound::SessionOpened { .. }]
        ));
    }

    #[test]
    fn scripted_peer_completes_a_turn_in_event_order() {
        let mut link = ScriptedLink::new().with_response("hello from agent");
        let session = SessionId::new(7);
        open(&mut link, session);
        link.request(Outbound::Prompt {
            session,
            text: "prompt".into(),
            attachments: Vec::new(),
        })
        .unwrap();
        let events = link.poll(8);
        assert!(matches!(
            events.as_slice(),
            [
                Inbound::Update {
                    session: event_session,
                    update: SessionUpdate::AgentMessageChunk { message_id: None, text }
                },
                Inbound::PromptFinished {
                    session: finished_session,
                    stop: PromptStop::EndTurn
                }
            ] if *event_session == session && *finished_session == session && text == "hello from agent"
        ));
    }

    #[test]
    fn scripted_peer_waits_for_and_records_a_permission_reply() {
        let mut link =
            ScriptedLink::new().with_permission(allow_or_reject_permission("Run a test action"));
        let session = SessionId::new(8);
        open(&mut link, session);
        link.request(Outbound::Prompt {
            session,
            text: "prompt".into(),
            attachments: Vec::new(),
        })
        .unwrap();
        let events = link.poll(8);
        let request = match events.as_slice() {
            [
                Inbound::Update { .. },
                Inbound::NeedsReply {
                    session: event_session,
                    request,
                    permission,
                },
            ] => {
                assert_eq!(*event_session, session);
                assert_eq!(permission.options[0].id, "allow-once");
                *request
            }
            _ => panic!("expected update followed by a permission request"),
        };
        assert!(
            link.poll(8).is_empty(),
            "the peer waits without further output"
        );
        link.request(Outbound::Reply {
            request,
            result: PermissionResult::Selected {
                option_id: "allow-once".into(),
            },
        })
        .unwrap();
        let events = link.poll(8);
        assert!(matches!(
            events.as_slice(),
            [
                Inbound::Update {
                    update: SessionUpdate::AgentMessageChunk { text, .. },
                    ..
                },
                Inbound::PromptFinished {
                    stop: PromptStop::EndTurn,
                    ..
                }
            ] if text == "permission answered"
        ));
        assert_eq!(
            link.replies(),
            &[(
                request,
                PermissionResult::Selected {
                    option_id: "allow-once".into()
                }
            )]
        );
    }

    #[test]
    fn full_data_queue_returns_busy_but_keeps_control_capacity() {
        let mut link = ScriptedLink::new().with_capacities(1, 1);
        link.request(Outbound::Start(launch())).unwrap();
        assert!(matches!(
            link.request(Outbound::NewSession(NewSession {
                local_id: SessionId::new(1),
                cwd: absolute_path("workspace"),
                mcp_servers: Vec::new(),
                model: None,
                effort: None,
                mode: None,
                directories: Vec::new(),
                restore: None,
            })),
            Err(AgentError::Busy)
        ));
        link.request(Outbound::Cancel {
            session: SessionId::new(1),
        })
        .expect("control traffic has independent capacity");
        assert_eq!(link.poll(8).len(), 1);
    }

    #[test]
    fn cancellation_answers_pending_permission_and_finishes_the_turn() {
        let mut link = ScriptedLink::new().with_permission(allow_or_reject_permission("Run"));
        let session = SessionId::new(9);
        open(&mut link, session);
        link.request(Outbound::Prompt {
            session,
            text: "prompt".into(),
            attachments: Vec::new(),
        })
        .unwrap();
        let events = link.poll(8);
        assert!(matches!(events.last(), Some(Inbound::NeedsReply { .. })));
        link.request(Outbound::Cancel { session }).unwrap();
        assert!(matches!(
            link.poll(8).as_slice(),
            [Inbound::PromptFinished {
                stop: PromptStop::Cancelled,
                ..
            }]
        ));
        assert!(matches!(link.replies(), [(_, PermissionResult::Cancelled)]));
    }

    #[test]
    fn stop_emits_child_exit_and_shutdown_is_idempotent() {
        let mut link = ScriptedLink::new();
        link.request(Outbound::Start(launch())).unwrap();
        assert!(matches!(link.poll(8).as_slice(), [Inbound::Initialized(_)]));
        link.request(Outbound::Stop).unwrap();
        assert!(matches!(
            link.poll(8).as_slice(),
            [Inbound::Exited { code: Some(0) }]
        ));
        assert!(link.is_stopped());
        link.shutdown(Duration::ZERO);
        assert!(link.poll(8).is_empty());
    }

    #[test]
    fn shutdown_cancels_a_pending_permission_before_reporting_exit() {
        let mut link = ScriptedLink::new().with_permission(allow_or_reject_permission("Run"));
        let session = SessionId::new(10);
        open(&mut link, session);
        link.request(Outbound::Prompt {
            session,
            text: "prompt".into(),
            attachments: Vec::new(),
        })
        .unwrap();
        assert!(matches!(
            link.poll(8).last(),
            Some(Inbound::NeedsReply { .. })
        ));
        link.shutdown(Duration::ZERO);
        assert!(matches!(
            link.poll(8).as_slice(),
            [
                Inbound::PromptFinished {
                    stop: PromptStop::Cancelled,
                    ..
                },
                Inbound::Exited { code: Some(0) }
            ]
        ));
        assert!(matches!(link.replies(), [(_, PermissionResult::Cancelled)]));
    }
}
