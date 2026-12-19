// SPDX-License-Identifier: GPL-3.0-only

use std::{
    collections::BTreeMap,
    num::NonZeroU16,
    time::{Duration, Instant},
};

use termera_domain::{
    ConnectionId, ConnectionProfile, ConnectionTarget, LocalePreference, Owner, RequestContext,
    SecretRef, Store, TenantId, UserId,
};
use termera_settings::{
    AppearanceSettings, Background, BuiltinTerminalTheme, KeyChord, Keybindings, Rgb,
    SettingsDocument, TerminalTheme, UiTheme,
};
use termera_storage::{SavedWorkspace, SqliteStore, merge_configuration};
use tokio::runtime::Handle;

fn owner() -> Owner {
    Owner {
        tenant_id: TenantId::new(1).unwrap(),
        user_id: UserId::new(1).unwrap(),
    }
}

fn request<'a>() -> RequestContext<'a> {
    RequestContext::new(owner(), Instant::now() + Duration::from_secs(10), &|| false)
}

fn profile(id: u128, name: &str, credential: Option<SecretRef>) -> ConnectionProfile {
    ConnectionProfile::new(
        ConnectionId::new(id).unwrap(),
        name.into(),
        ConnectionTarget::Ssh {
            host: "2001:db8::1".into(),
            port: NonZeroU16::new(22).unwrap(),
            username: Some("operator".into()),
        },
        credential,
    )
    .unwrap()
}

fn settings(theme: UiTheme, fallback: &str) -> SettingsDocument {
    let overrides = BTreeMap::from([(
        "files.open".to_owned(),
        KeyChord::parse("ctrl+alt+u").unwrap(),
    )]);
    SettingsDocument::new(
        AppearanceSettings::new(
            theme,
            TerminalTheme::Builtin(BuiltinTerminalTheme::TermeraLight),
            Background::Color {
                value: Rgb::new(0x10, 0x14, 0x1c),
            },
        )
        .unwrap(),
        Keybindings::new(overrides).unwrap(),
        fallback.to_owned(),
    )
    .unwrap()
}

#[tokio::test]
async fn settings_round_trip_and_follow_the_archive() {
    let source = SqliteStore::open(":memory:", Handle::current()).unwrap();
    let target = SqliteStore::open(":memory:", Handle::current()).unwrap();
    let document = settings(UiTheme::Dark, "de");
    assert_eq!(
        source.settings(request()).await.unwrap(),
        SettingsDocument::default()
    );
    source.save_settings(request(), &document).await.unwrap();
    assert_eq!(source.settings(request()).await.unwrap(), document);

    let archive = source.export_configuration(request()).await.unwrap();
    let json: serde_json::Value = serde_json::from_slice(&archive).unwrap();
    assert_eq!(json["version"], 2);
    assert_eq!(json["settings"]["appearance"]["theme"], "dark");
    target
        .import_configuration(request(), archive)
        .await
        .unwrap();
    assert_eq!(target.settings(request()).await.unwrap(), document);
}

#[tokio::test]
async fn client_defaults_do_not_replace_an_explicit_theme_or_write_a_document() {
    let store = SqliteStore::open(":memory:", Handle::current()).unwrap();
    let graphite = settings(UiTheme::Dark, "en");
    assert_eq!(
        store
            .settings_or(request(), graphite.clone())
            .await
            .unwrap(),
        graphite
    );
    assert_eq!(
        store.settings(request()).await.unwrap(),
        SettingsDocument::default()
    );

    for theme in [UiTheme::System, UiTheme::Light, UiTheme::HighContrast] {
        let saved = settings(theme, "de");
        store.save_settings(request(), &saved).await.unwrap();
        assert_eq!(
            store
                .settings_or(request(), graphite.clone())
                .await
                .unwrap(),
            saved
        );
    }
}

#[tokio::test]
async fn three_way_merge_combines_independent_changes() {
    let base = SqliteStore::open(":memory:", Handle::current()).unwrap();
    let local = SqliteStore::open(":memory:", Handle::current()).unwrap();
    let remote = SqliteStore::open(":memory:", Handle::current()).unwrap();
    let first = profile(1, "First", None);
    let second = profile(2, "Second", None);
    for store in [&base, &local, &remote] {
        store
            .save_settings(request(), &settings(UiTheme::System, "en"))
            .await
            .unwrap();
    }
    base.save_connection(request(), first.clone())
        .await
        .unwrap();
    base.save_connection(request(), second.clone())
        .await
        .unwrap();

    local
        .save_connection(request(), profile(1, "First local", None))
        .await
        .unwrap();
    local
        .save_connection(request(), profile(3, "Third", None))
        .await
        .unwrap();
    local
        .save_settings(request(), &settings(UiTheme::Dark, "en"))
        .await
        .unwrap();

    remote.save_connection(request(), first).await.unwrap();
    remote.save_connection(request(), second).await.unwrap();
    remote
        .save_connection(request(), profile(4, "Fourth", None))
        .await
        .unwrap();
    remote
        .save_settings(request(), &settings(UiTheme::System, "de"))
        .await
        .unwrap();

    let base = base.export_configuration(request()).await.unwrap();
    let local = local.export_configuration(request()).await.unwrap();
    let remote = remote.export_configuration(request()).await.unwrap();
    let merged = merge_configuration(Some(&base), &local, &remote).unwrap();
    assert!(merged.conflicts.is_empty(), "{:?}", merged.conflicts);
    let json: serde_json::Value = serde_json::from_slice(&merged.encoded).unwrap();
    let names = json["connections"]
        .as_array()
        .unwrap()
        .iter()
        .map(|record| record["metadata"]["name"].as_str().unwrap())
        .collect::<Vec<_>>();
    assert_eq!(names, vec!["First local", "Third", "Fourth"]);
    assert_eq!(json["settings"]["appearance"]["theme"], "dark");
    assert_eq!(json["settings"]["locale_fallback"], "de");
}

#[tokio::test]
async fn three_way_merge_reports_same_value_conflicts_and_keeps_local() {
    let base = SqliteStore::open(":memory:", Handle::current()).unwrap();
    let local = SqliteStore::open(":memory:", Handle::current()).unwrap();
    let remote = SqliteStore::open(":memory:", Handle::current()).unwrap();
    base.save_connection(request(), profile(1, "Base", None))
        .await
        .unwrap();
    base.save_settings(request(), &settings(UiTheme::System, "en"))
        .await
        .unwrap();
    local
        .save_connection(request(), profile(1, "Local", None))
        .await
        .unwrap();
    local
        .save_settings(request(), &settings(UiTheme::Dark, "en"))
        .await
        .unwrap();
    remote
        .save_connection(request(), profile(1, "Remote", None))
        .await
        .unwrap();
    remote
        .save_settings(request(), &settings(UiTheme::Light, "en"))
        .await
        .unwrap();

    let merged = merge_configuration(
        Some(&base.export_configuration(request()).await.unwrap()),
        &local.export_configuration(request()).await.unwrap(),
        &remote.export_configuration(request()).await.unwrap(),
    )
    .unwrap();
    assert_eq!(merged.conflicts.len(), 2);
    assert!(
        merged
            .conflicts
            .iter()
            .any(|conflict| conflict.section == "connections")
    );
    assert!(
        merged
            .conflicts
            .iter()
            .any(|conflict| conflict.key == "settings.appearance.theme")
    );
    let json: serde_json::Value = serde_json::from_slice(&merged.encoded).unwrap();
    assert_eq!(json["connections"][0]["metadata"]["name"], "Local");
    assert_eq!(json["settings"]["appearance"]["theme"], "dark");
}

#[tokio::test]
async fn merged_archive_replaces_state_and_preserves_credential_references() {
    let destination = SqliteStore::open(":memory:", Handle::current()).unwrap();
    let source = SqliteStore::open(":memory:", Handle::current()).unwrap();
    let reference = SecretRef::new(42).unwrap();
    let first = profile(1, "Old name", Some(reference));
    let second = profile(2, "Removed", None);
    destination
        .save_connection(request(), first.clone())
        .await
        .unwrap();
    destination
        .save_connection(request(), second)
        .await
        .unwrap();
    destination
        .save_workspace(
            request(),
            SavedWorkspace::new("Old workspace".into(), vec![first.id()]).unwrap(),
        )
        .await
        .unwrap();
    destination
        .save_settings(request(), &settings(UiTheme::Dark, "en"))
        .await
        .unwrap();
    destination
        .save_locale_preference(request(), LocalePreference::explicit("fr").unwrap())
        .await
        .unwrap();

    source
        .save_connection(request(), profile(1, "New name", None))
        .await
        .unwrap();
    source
        .save_connection(request(), profile(3, "Added", None))
        .await
        .unwrap();
    source
        .save_workspace(
            request(),
            SavedWorkspace::new(
                "New workspace".into(),
                vec![ConnectionId::new(1).unwrap(), ConnectionId::new(3).unwrap()],
            )
            .unwrap(),
        )
        .await
        .unwrap();
    source
        .save_settings(request(), &settings(UiTheme::Light, "de"))
        .await
        .unwrap();
    source
        .save_locale_preference(request(), LocalePreference::explicit("de").unwrap())
        .await
        .unwrap();

    destination
        .replace_configuration(
            request(),
            source.export_configuration(request()).await.unwrap(),
        )
        .await
        .unwrap();

    let connections = destination.list_connections(request()).await.unwrap();
    let names = connections
        .iter()
        .map(|profile| (profile.id(), profile.name().to_owned()))
        .collect::<Vec<_>>();
    assert_eq!(
        names,
        vec![
            (ConnectionId::new(1).unwrap(), "New name".to_owned()),
            (ConnectionId::new(3).unwrap(), "Added".to_owned()),
        ]
    );
    assert_eq!(connections[0].credential(), Some(reference));
    assert_eq!(connections[1].credential(), None);
    let workspaces = destination.workspaces(request()).await.unwrap();
    assert_eq!(workspaces.len(), 1);
    assert_eq!(workspaces[0].name(), "New workspace");
    assert_eq!(
        destination.settings(request()).await.unwrap(),
        settings(UiTheme::Light, "de")
    );
    assert_eq!(
        destination
            .locale_preference(request())
            .await
            .unwrap()
            .tag(),
        Some("de")
    );
}

#[tokio::test]
async fn legacy_archives_keep_current_settings() {
    let source = SqliteStore::open(":memory:", Handle::current()).unwrap();
    let destination = SqliteStore::open(":memory:", Handle::current()).unwrap();
    let current = settings(UiTheme::Dark, "en");
    destination
        .save_settings(request(), &current)
        .await
        .unwrap();
    source
        .save_connection(request(), profile(1, "Imported", None))
        .await
        .unwrap();
    let mut archive: serde_json::Value =
        serde_json::from_slice(&source.export_configuration(request()).await.unwrap()).unwrap();
    archive["version"] = serde_json::json!(1);
    archive.as_object_mut().unwrap().remove("settings");
    destination
        .import_configuration(request(), serde_json::to_vec(&archive).unwrap())
        .await
        .unwrap();
    assert_eq!(destination.settings(request()).await.unwrap(), current);
    assert_eq!(
        destination.list_connections(request()).await.unwrap().len(),
        1
    );
}

#[tokio::test]
async fn native_terminal_preferences_are_bounded_local_and_owner_scoped() {
    use termera_storage::TerminalPreferences;

    let store = SqliteStore::open(":memory:", Handle::current()).unwrap();
    let prefs = TerminalPreferences {
        font_px: 18,
        history_lines: 1500,
        cursor_shape: 2,
        cursor_blink: true,
    };
    store
        .save_terminal_preferences(request(), prefs)
        .await
        .unwrap();
    for invalid in [
        TerminalPreferences {
            cursor_shape: 3,
            ..prefs
        },
        TerminalPreferences {
            font_px: 23,
            ..prefs
        },
        TerminalPreferences {
            history_lines: 65535,
            ..prefs
        },
    ] {
        assert_eq!(
            store.save_terminal_preferences(request(), invalid).await,
            Err(termera_domain::Error::InvalidInput)
        );
    }
    let mut other = owner();
    other.user_id = UserId::new(2).unwrap();
    let context = RequestContext::new(other, Instant::now() + Duration::from_secs(5), &|| false);
    assert_eq!(
        store.terminal_preferences(context).await.unwrap(),
        TerminalPreferences::default()
    );
    let archive = store.export_configuration(request()).await.unwrap();
    let copy = SqliteStore::open(":memory:", Handle::current()).unwrap();
    copy.import_configuration(request(), archive).await.unwrap();
    assert_eq!(
        copy.terminal_preferences(request()).await.unwrap(),
        TerminalPreferences::default()
    );
    assert_eq!(store.terminal_preferences(request()).await.unwrap(), prefs);
}

#[tokio::test]
async fn transfer_preferences_survive_reopening_but_never_follow_an_archive() {
    use termera_storage::TransferPreferences;
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("preferences.sqlite");
    let store = SqliteStore::open(&path, Handle::current()).unwrap();
    let prefs = TransferPreferences {
        keep_both: true,
        restart: true,
    };
    assert_eq!(
        store.transfer_preferences(request()).await.unwrap(),
        TransferPreferences::default()
    );
    store
        .save_transfer_preferences(request(), prefs)
        .await
        .unwrap();
    drop(store);
    let store = SqliteStore::open(&path, Handle::current()).unwrap();
    assert_eq!(store.transfer_preferences(request()).await.unwrap(), prefs);
    let mut other = owner();
    other.user_id = UserId::new(42).unwrap();
    let context = RequestContext::new(other, Instant::now() + Duration::from_secs(5), &|| false);
    assert_eq!(
        store.transfer_preferences(context).await.unwrap(),
        TransferPreferences::default()
    );
    let copy = SqliteStore::open(":memory:", Handle::current()).unwrap();
    copy.import_configuration(
        request(),
        store.export_configuration(request()).await.unwrap(),
    )
    .await
    .unwrap();
    assert_eq!(
        copy.transfer_preferences(request()).await.unwrap(),
        TransferPreferences::default()
    );
    store
        .save_transfer_preferences(request(), TransferPreferences::default())
        .await
        .unwrap();
    assert_eq!(
        store.transfer_preferences(request()).await.unwrap(),
        TransferPreferences::default()
    );
}
