use std::future::Future;
use std::time::Duration;

use rmcp::model::{
    CancelledNotificationParam, ClientResult, ElicitRequest, ElicitRequestParams,
    ElicitationAction, ElicitationSchema, ServerRequest,
};
use rmcp::service::{ElicitationMode, PeerRequestOptions, RequestContext};
use rmcp::RoleServer;

/// A prompt left open longer than this is dropped: the price has moved.
const TIMEOUT: Duration = Duration::from_secs(120);

/// Proof that a write may be sent. Only this module can make one.
pub struct Approval(());

impl Approval {
    /// For a write that moves no funds.
    pub const fn not_needed() -> Self {
        Self(())
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ApprovalPolicy {
    AskUser,
    /// `--allow-dangerous`: only the MCP client's own tool approval is left.
    TrustClient,
}

impl ApprovalPolicy {
    /// Ask the user, not the model. `action` tells them what will be done, and
    /// only runs when they are asked. `Err` is the reason nothing was sent.
    pub async fn approve(
        self,
        context: &RequestContext<RoleServer>,
        network: &str,
        action: impl Future<Output = Result<String, String>>,
    ) -> Result<Approval, String> {
        if self == Self::TrustClient {
            return Ok(Approval(()));
        }

        let modes = context.peer.supported_elicitation_modes();
        if !modes.contains(&ElicitationMode::Form) {
            return Err("Not sent: this needs the user's approval, and this MCP client cannot ask \
                        for it (no elicitation support). Tell the user."
                .to_owned());
        }

        let question = ElicitRequestParams::FormElicitationParams {
            meta: None,
            message: format!("LN Markets {network}. Approve?\n{}", action.await?),
            requested_schema: ElicitationSchema::new(Default::default()),
        };
        let prompt = context
            .peer
            .send_cancellable_request(
                ServerRequest::ElicitRequest(ElicitRequest::new(question)),
                PeerRequestOptions::with_timeout(TIMEOUT),
            )
            .await
            .map_err(|error| format!("Not sent: could not ask the user ({error})."))?;
        let prompt_id = prompt.id.clone();

        let answer = tokio::select! {
            biased;
            () = context.ct.cancelled() => {
                let withdrawn = CancelledNotificationParam::new(Some(prompt_id), None);
                // The call is refused either way: this only closes the prompt.
                let _ = context.peer.notify_cancelled(withdrawn).await;
                return Err("Not sent: the call was cancelled.".to_owned());
            }
            answer = prompt.await_response() => answer,
        };

        match answer {
            Ok(ClientResult::ElicitResult(answer)) if answer.action == ElicitationAction::Accept => {
                Ok(Approval(()))
            }
            Ok(_) => Err("Not sent: the user declined.".to_owned()),
            Err(error) => Err(format!("Not sent: no answer from the user ({error}).")),
        }
    }
}
