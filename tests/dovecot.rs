//! The connection layer against a real, strict server: the Dovecot that `compose.yaml` starts.

mod support;

use laravel::Application;
use laravel::time::SignedDuration;
use laravel_mailbox_sync::SyncError;

#[laravel::test(app = support::app)]
async fn start_puts_the_cursor_after_the_mail_already_there(app: Application) {
    require_dovecot!();
    app.freeze_second();
    let mut session = support::session().await;
    let folder = support::folder(&mut session).await;
    let received = laravel::now().timestamp() - SignedDuration::from_hours(48);
    for id in ["old-1", "old-2"] {
        let message = support::message("coach@club.org", id);
        support::append(&mut session, &folder, message, received).await;
    }
    let status = session.status(&folder, "(UIDVALIDITY)").await.unwrap();

    let account = support::sam();
    let cursor = support::imap(&account)
        .folder(&folder)
        .start()
        .await
        .unwrap();

    assert_eq!(cursor.folder, folder);
    assert_eq!(Some(cursor.uid_validity), status.uid_validity);
    assert_eq!(cursor.next_uid, 3);
    assert_eq!(cursor.since, laravel::now().timestamp());
    assert_eq!(cursor.checked_at, cursor.since);
}

#[laravel::test(app = support::app)]
async fn a_wrong_password_is_auth_failed() {
    require_dovecot!();
    let account = support::dovecot(support::USER, "not-the-password");

    let error = support::imap(&account).start().await.unwrap_err();

    assert!(
        matches!(error, SyncError::AuthFailed(ref text) if text.contains("[AUTHENTICATIONFAILED]")),
        "{error:?}"
    );
    assert!(error.is_permanent());
}

#[laravel::test(app = support::app)]
async fn a_folder_that_doesnt_exist_is_folder_missing() {
    require_dovecot!();
    let account = support::sam();

    let error = support::imap(&account)
        .folder("No such folder")
        .start()
        .await
        .unwrap_err();

    assert!(matches!(error, SyncError::FolderMissing(_)), "{error:?}");
}

#[tokio::test]
async fn check_tests_the_login_without_the_application_or_a_cursor() {
    require_dovecot!();
    let account = support::sam();
    support::imap(&account).check().await.unwrap();

    let wrong = support::dovecot(support::USER, "not-the-password");
    let error = support::imap(&wrong).check().await.unwrap_err();

    assert!(matches!(error, SyncError::AuthFailed(_)), "{error:?}");
}
