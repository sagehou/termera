// SPDX-License-Identifier: GPL-3.0-only

use std::{
    sync::Arc,
    time::{Duration, Instant},
};

use termera_domain::{LocalePreference, Owner, RequestContext, TenantId, UserId};
use termera_i18n::resolve_language;
use termera_native::Application;
use termera_storage::SqliteStore;
use termera_test_fixtures::MockSessionProvider;
use tokio::runtime::Handle;

#[tokio::test]
async fn saved_language_overrides_the_next_startup_and_system_default_uses_the_environment() {
    let directory = tempfile::tempdir().unwrap();
    let path = directory.path().join("preferences.sqlite3");
    let make_app = || {
        Application::new(
            Arc::new(SqliteStore::open(&path, Handle::current()).unwrap()),
            Arc::new(MockSessionProvider::default()),
        )
    };
    let owner = Owner {
        tenant_id: TenantId::new(1).unwrap(),
        user_id: UserId::new(2).unwrap(),
    };
    let request = RequestContext::new(owner, Instant::now() + Duration::from_secs(10), &|| false);
    {
        let app = make_app();
        app.save_locale_preference(request, LocalePreference::explicit("en").unwrap())
            .await
            .unwrap();
    }
    let environment = ["ja-JP", "zh-SG"];
    {
        let app = make_app();
        let saved = app.locale_preference(request).await.unwrap();
        assert_eq!(resolve_language(&saved, environment), "en");
        app.save_locale_preference(request, LocalePreference::default())
            .await
            .unwrap();
    }
    let saved = make_app().locale_preference(request).await.unwrap();
    assert_eq!(resolve_language(&saved, environment), "zh-Hans");
}
