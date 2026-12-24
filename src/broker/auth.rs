//! Session secret verification and wait authorization checks.

use crate::core::{DomainError, SessionId, SessionSecret};
use crate::protocol::mcp::WaitForMessageParams;

use super::service::{BrokerError, BrokerService};

/// Explicit authentication and auto-registration plan for `wait_for_message`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum WaitAuthPlan {
    /// Connection is already bound to a session; authorize against that binding without
    /// auto-registering or recovering missing sessions.
    Bound,
    /// Connection is unbound, no `session_secret` was supplied, and full registration
    /// metadata (`session_id`, `vendor`, `workspace`) is present: auto-register before waiting.
    AutoRegister,
    /// Connection is unbound and either a `session_secret` was supplied or registration
    /// metadata is incomplete: verify secret first, and when `can_recover_missing` is true,
    /// re-register seamlessly if the session row is absent (for example after a DB reset).
    AuthenticateOrRecover { can_recover_missing: bool },
}

impl WaitAuthPlan {
    /// Classifies how `wait_for_message` should authenticate or auto-register the caller.
    pub fn plan(bound_session: Option<&(SessionId, u64)>, params: &WaitForMessageParams) -> Self {
        if bound_session.is_some() {
            return Self::Bound;
        }
        let has_registration_metadata = params
            .session_id
            .as_deref()
            .is_some_and(|s| !s.trim().is_empty())
            && params
                .vendor
                .as_deref()
                .is_some_and(|s| !s.trim().is_empty())
            && params
                .workspace
                .as_deref()
                .is_some_and(|s| !s.trim().is_empty());
        let has_secret = params
            .session_secret
            .as_deref()
            .is_some_and(|s| !s.trim().is_empty());
        if !has_secret && has_registration_metadata {
            Self::AutoRegister
        } else {
            Self::AuthenticateOrRecover {
                can_recover_missing: has_registration_metadata,
            }
        }
    }
}

impl BrokerService {
    /// Resolves and authorizes the acting session and its active ownership epoch.
    pub async fn resolve_authorized_session_with_epoch(
        &self,
        bound_session: Option<&(SessionId, u64)>,
        requested: Option<&str>,
        provided_secret: Option<&str>,
    ) -> Result<(SessionId, u64), BrokerError> {
        match bound_session {
            Some((bound_id, bound_epoch)) => match requested.filter(|s| !s.trim().is_empty()) {
                None => {
                    let active_epoch = {
                        let store = self.store.lock().await;
                        store.get_session(bound_id)?.map(|s| s.session_epoch)
                    };
                    if active_epoch == Some(*bound_epoch) {
                        Ok((bound_id.clone(), *bound_epoch))
                    } else {
                        Err(BrokerError::Domain(DomainError::UnauthorizedSession {
                            session_id: bound_id.clone(),
                        }))
                    }
                }
                Some(raw) => {
                    let parsed = SessionId::parse(raw)?;
                    if parsed == *bound_id {
                        let active_epoch = {
                            let store = self.store.lock().await;
                            store.get_session(bound_id)?.map(|s| s.session_epoch)
                        };
                        if active_epoch == Some(*bound_epoch) {
                            return Ok((parsed, *bound_epoch));
                        }
                        return Err(BrokerError::Domain(DomainError::UnauthorizedSession {
                            session_id: parsed,
                        }));
                    }
                    // Allow switching a bound connection to a renamed/pre-registered target
                    // session only when the caller proves ownership with a valid session_secret.
                    if let Some(raw_secret) = provided_secret.filter(|s| !s.trim().is_empty()) {
                        let secret = SessionSecret::parse(raw_secret)?;
                        let verified_epoch = {
                            let store = self.store.lock().await;
                            if store.verify_session_secret(&parsed, &secret)? {
                                store.get_session(&parsed)?.map(|s| s.session_epoch)
                            } else {
                                None
                            }
                        };
                        if let Some(epoch) = verified_epoch {
                            return Ok((parsed, epoch));
                        }
                    }
                    Err(BrokerError::Domain(DomainError::UnauthorizedSession {
                        session_id: parsed,
                    }))
                }
            },
            None => {
                let Some(raw_id) = requested.filter(|s| !s.trim().is_empty()) else {
                    return Err(BrokerError::Domain(DomainError::SessionNotBound));
                };
                let parsed = SessionId::parse(raw_id)?;
                let Some(raw_secret) = provided_secret.filter(|s| !s.trim().is_empty()) else {
                    return Err(BrokerError::Domain(DomainError::SessionNotBound));
                };
                let secret = SessionSecret::parse(raw_secret)?;
                let verified_epoch = {
                    let store = self.store.lock().await;
                    if store.verify_session_secret(&parsed, &secret)? {
                        store.get_session(&parsed)?.map(|s| s.session_epoch)
                    } else {
                        None
                    }
                };
                if let Some(epoch) = verified_epoch {
                    Ok((parsed, epoch))
                } else {
                    Err(BrokerError::Domain(DomainError::UnauthorizedSession {
                        session_id: parsed,
                    }))
                }
            }
        }
    }

    /// Resolves and authorizes the acting session for `send_message` or `wait_for_message`.
    pub async fn resolve_authorized_session(
        &self,
        bound_session: Option<&(SessionId, u64)>,
        requested: Option<&str>,
        provided_secret: Option<&str>,
    ) -> Result<SessionId, BrokerError> {
        self.resolve_authorized_session_with_epoch(bound_session, requested, provided_secret)
            .await
            .map(|(session_id, _)| session_id)
    }
}
