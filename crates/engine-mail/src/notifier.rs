//! Account messages (password reset, welcome, workflow notices) as email.

use engine_auth::notify::{AccountNotifier, Message, SendFuture};

use crate::Mailer;

/// Sends account messages through a [`Mailer`] (queued as jobs).
#[derive(Clone)]
pub struct MailNotifier {
    pub mailer: Mailer,
}

impl AccountNotifier for MailNotifier {
    fn send(&self, msg: Message) -> SendFuture<'_> {
        Box::pin(async move {
            // Suppressed addresses (bounces, complaints) are not even
            // queued; delivery checks again for mail queued before.
            if let Some(reason) = crate::suppress::check(self.mailer.jobs().db(), &msg.to).await? {
                eprintln!(
                    "notify: `{}` not sent: {} is on the suppression list ({reason})",
                    msg.template, msg.to
                );
                return Ok(());
            }
            self.mailer
                .send(&msg.to, &msg.to_name, &msg.template, msg.data)
                .await
                .map(|_| ())
        })
    }

    fn delivers(&self) -> bool {
        self.mailer.configured()
    }
}
