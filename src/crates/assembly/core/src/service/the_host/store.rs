//! cases.json persistence wrapper for the the_host work-case ledger.

use super::service::now_ms;
use crate::infrastructure::storage::{PersistenceService, StorageOptions};
use crate::infrastructure::PathManager;
use crate::util::errors::{OpenBitFunError, OpenBitFunResult};
use openbitfun_product_domains::the_host::{
    parse_events_file_content, parse_knowledge_file_content, parse_settings_file_content,
    parse_standing_orders_file_content, KnowledgeClaim, StandingOrder, TheHostCasesFile,
    TheHostEventsFile, TheHostKnowledgeFile, TheHostQuietWindow, TheHostSettingsFile,
    TheHostStandingOrdersFile, WorkCase, WorkCaseEvent, THE_HOST_CASES_VERSION,
    THE_HOST_EVENTS_VERSION, THE_HOST_KNOWLEDGE_VERSION, THE_HOST_SETTINGS_VERSION,
    THE_HOST_STANDING_ORDERS_VERSION,
};
use std::collections::HashMap;
use std::path::Path;
use std::path::PathBuf;
use std::sync::Arc;
use tokio::fs;

pub(super) struct TheHostCaseStore {
    persistence: PersistenceService,
    path_manager: Arc<PathManager>,
}

impl TheHostCaseStore {
    pub(super) async fn new(path_manager: Arc<PathManager>) -> OpenBitFunResult<Self> {
        let the_host_dir = path_manager.user_the_host_dir();
        path_manager.ensure_dir(&the_host_dir).await?;

        let persistence = PersistenceService::new(the_host_dir).await?;

        Ok(Self {
            persistence,
            path_manager,
        })
    }

    fn cases_file_path(&self) -> PathBuf {
        self.path_manager.the_host_cases_file()
    }

    fn events_file_path(&self) -> PathBuf {
        self.path_manager.the_host_events_file()
    }

    fn standing_orders_file_path(&self) -> PathBuf {
        self.path_manager.the_host_standing_orders_file()
    }

    fn knowledge_file_path(&self) -> PathBuf {
        self.path_manager.the_host_knowledge_file()
    }

    fn settings_file_path(&self) -> PathBuf {
        self.path_manager.the_host_settings_file()
    }

    pub(super) async fn load(&self) -> OpenBitFunResult<TheHostCasesFile> {
        let cases_file_path = self.cases_file_path();
        if !cases_file_path.exists() {
            return Ok(TheHostCasesFile::default());
        }

        let content = fs::read_to_string(&cases_file_path)
            .await
            .map_err(|error| OpenBitFunError::service(format!("Failed to read file: {}", error)))?;

        parse_cases_file_content(&content, &cases_file_path)
    }

    /// Loads the append-only event log; a missing file reads as empty.
    pub(super) async fn load_events(&self) -> OpenBitFunResult<Vec<WorkCaseEvent>> {
        let events_file_path = self.events_file_path();
        if !events_file_path.exists() {
            return Ok(Vec::new());
        }

        let content = fs::read_to_string(&events_file_path)
            .await
            .map_err(|error| OpenBitFunError::service(format!("Failed to read file: {}", error)))?;

        parse_events_file_content(&content)
            .map(|file| file.events)
            .map_err(|error| unsupported_events_file(&events_file_path, error))
    }

    /// Persists the whole event log in append order. Events are never dropped
    /// or reordered here: callers only ever grow the vector.
    pub(super) async fn save_events(&self, events: &[WorkCaseEvent]) -> OpenBitFunResult<()> {
        let data = TheHostEventsFile {
            version: THE_HOST_EVENTS_VERSION,
            events: events.to_vec(),
        };

        self.persistence
            .save_json("events", &data, StorageOptions::default())
            .await
    }

    pub(super) async fn save_cases(&self, cases: Vec<WorkCase>) -> OpenBitFunResult<()> {
        let mut cases = cases;
        cases.sort_by(|left, right| {
            left.created_at_ms
                .cmp(&right.created_at_ms)
                .then_with(|| left.id.cmp(&right.id))
        });

        let data = TheHostCasesFile {
            version: THE_HOST_CASES_VERSION,
            cases,
        };

        self.persistence
            .save_json("cases", &data, StorageOptions::default())
            .await
    }

    /// Loads the standing-order registry; a missing file reads as empty.
    pub(super) async fn load_standing_orders(&self) -> OpenBitFunResult<Vec<StandingOrder>> {
        let standing_orders_file_path = self.standing_orders_file_path();
        if !standing_orders_file_path.exists() {
            return Ok(Vec::new());
        }

        let content = fs::read_to_string(&standing_orders_file_path)
            .await
            .map_err(|error| OpenBitFunError::service(format!("Failed to read file: {}", error)))?;

        parse_standing_orders_file_content(&content)
            .map(|file| file.standing_orders)
            .map_err(|error| unsupported_standing_orders_file(&standing_orders_file_path, error))
    }

    /// Persists the whole standing-order registry in stable id order.
    pub(super) async fn save_standing_orders(
        &self,
        orders: &[StandingOrder],
    ) -> OpenBitFunResult<()> {
        let mut orders = orders.to_vec();
        orders.sort_by(|left, right| left.id.cmp(&right.id));

        let data = TheHostStandingOrdersFile {
            version: THE_HOST_STANDING_ORDERS_VERSION,
            standing_orders: orders,
        };

        self.persistence
            .save_json("standing_orders", &data, StorageOptions::default())
            .await
    }

    /// Loads the distilled knowledge claims; a missing file reads as empty.
    pub(super) async fn load_knowledge(&self) -> OpenBitFunResult<Vec<KnowledgeClaim>> {
        let knowledge_file_path = self.knowledge_file_path();
        if !knowledge_file_path.exists() {
            return Ok(Vec::new());
        }

        let content = fs::read_to_string(&knowledge_file_path)
            .await
            .map_err(|error| OpenBitFunError::service(format!("Failed to read file: {}", error)))?;

        parse_knowledge_file_content(&content)
            .map(|file| file.claims)
            .map_err(|error| unsupported_knowledge_file(&knowledge_file_path, error))
    }

    /// Persists the whole claim registry in claim order.
    pub(super) async fn save_knowledge(&self, claims: &[KnowledgeClaim]) -> OpenBitFunResult<()> {
        let data = TheHostKnowledgeFile {
            version: THE_HOST_KNOWLEDGE_VERSION,
            claims: claims.to_vec(),
        };

        self.persistence
            .save_json("knowledge", &data, StorageOptions::default())
            .await
    }

    /// Loads the governance settings; a missing file reads as the default
    /// (unwritten storage), not as an error.
    pub(super) async fn load_settings(&self) -> OpenBitFunResult<TheHostSettingsFile> {
        let settings_file_path = self.settings_file_path();
        if !settings_file_path.exists() {
            return Ok(TheHostSettingsFile::default());
        }

        let content = fs::read_to_string(&settings_file_path)
            .await
            .map_err(|error| OpenBitFunError::service(format!("Failed to read file: {}", error)))?;

        parse_settings_file_content(&content)
            .map_err(|error| unsupported_settings_file(&settings_file_path, error))
    }

    /// Persists the governance settings wholesale.
    pub(super) async fn save_settings(
        &self,
        settings: &TheHostSettingsFile,
    ) -> OpenBitFunResult<()> {
        self.persistence
            .save_json("settings", settings, StorageOptions::default())
            .await
    }
}

fn unsupported_cases_file(cases_file_path: &Path, detail: impl AsRef<str>) -> OpenBitFunError {
    OpenBitFunError::config(format!(
        "Unsupported the-host cases persistence format in {}: {}. The file was left unchanged; explicit data migration is required",
        cases_file_path.display(),
        detail.as_ref()
    ))
}

fn unsupported_events_file(events_file_path: &Path, detail: impl AsRef<str>) -> OpenBitFunError {
    OpenBitFunError::config(format!(
        "Unsupported the-host events persistence format in {}: {}. The file was left unchanged; explicit data migration is required",
        events_file_path.display(),
        detail.as_ref()
    ))
}

fn unsupported_standing_orders_file(
    standing_orders_file_path: &Path,
    detail: impl AsRef<str>,
) -> OpenBitFunError {
    OpenBitFunError::config(format!(
        "Unsupported the-host standing orders persistence format in {}: {}. The file was left unchanged; explicit data migration is required",
        standing_orders_file_path.display(),
        detail.as_ref()
    ))
}

fn unsupported_knowledge_file(
    knowledge_file_path: &Path,
    detail: impl AsRef<str>,
) -> OpenBitFunError {
    OpenBitFunError::config(format!(
        "Unsupported the-host knowledge persistence format in {}: {}. The file was left unchanged; explicit data migration is required",
        knowledge_file_path.display(),
        detail.as_ref()
    ))
}

fn unsupported_settings_file(
    settings_file_path: &Path,
    detail: impl AsRef<str>,
) -> OpenBitFunError {
    OpenBitFunError::config(format!(
        "Unsupported the-host settings persistence format in {}: {}. The file was left unchanged; explicit data migration is required",
        settings_file_path.display(),
        detail.as_ref()
    ))
}

fn parse_cases_file_content(
    content: &str,
    cases_file_path: &Path,
) -> OpenBitFunResult<TheHostCasesFile> {
    openbitfun_product_domains::the_host::parse_cases_file_content(content)
        .map_err(|error| unsupported_cases_file(cases_file_path, error))
}

/// Ensures a case id is unique across the ledger; retries with a fresh suffix.
pub(super) fn generate_case_id(cases: &HashMap<String, WorkCase>) -> String {
    loop {
        let uuid = uuid::Uuid::new_v4().simple().to_string();
        let id = format!("case_{}", &uuid[..8]);
        if !cases.contains_key(&id) {
            return id;
        }
    }
}

/// Ensures a work-item id is unique inside its case.
pub(super) fn generate_work_item_id(case: &WorkCase) -> String {
    loop {
        let uuid = uuid::Uuid::new_v4().simple().to_string();
        let id = format!("item_{}", &uuid[..8]);
        if !case.work_items.iter().any(|item| item.id == id) {
            return id;
        }
    }
}

/// Ensures an event id is unique across the append-only event log.
pub(super) fn generate_event_id(events: &[WorkCaseEvent]) -> String {
    loop {
        let uuid = uuid::Uuid::new_v4().simple().to_string();
        let id = format!("evt_{}", &uuid[..8]);
        if !events.iter().any(|event| event.id == id) {
            return id;
        }
    }
}

/// Ensures a standing-order id is unique across the registry.
pub(super) fn generate_standing_order_id(orders: &HashMap<String, StandingOrder>) -> String {
    loop {
        let uuid = uuid::Uuid::new_v4().simple().to_string();
        let id = format!("so_{}", &uuid[..8]);
        if !orders.contains_key(&id) {
            return id;
        }
    }
}

/// Ensures a knowledge-claim id is unique across the claim registry.
pub(super) fn generate_claim_id(claims: &[KnowledgeClaim]) -> String {
    loop {
        let uuid = uuid::Uuid::new_v4().simple().to_string();
        let id = format!("claim_{}", &uuid[..8]);
        if !claims.iter().any(|claim| claim.id == id) {
            return id;
        }
    }
}

/// Touches the mutable timestamps of a case before persisting it.
pub(super) fn touch_case(case: &mut WorkCase) {
    case.updated_at_ms = now_ms();
    case.revision = case.revision.saturating_add(1);
}

#[cfg(test)]
mod tests {
    use super::*;
    use openbitfun_product_domains::the_host::{WorkCaseState, WorkItem, WorkItemState};

    fn sample_case(id: &str, created_at_ms: i64) -> WorkCase {
        WorkCase {
            id: id.to_string(),
            title: format!("case {}", id),
            state: WorkCaseState::Proposed,
            outcome: None,
            next_action: None,
            work_items: Vec::new(),
            run_ids: Vec::new(),
            standing_order_id: None,
            budget: None,
            created_at_ms,
            updated_at_ms: created_at_ms,
            revision: 0,
        }
    }

    #[test]
    fn generate_case_id_is_unique_within_ledger() {
        let cases = HashMap::from([
            ("case_aaaa1111".to_string(), sample_case("case_aaaa1111", 1)),
            ("case_bbbb2222".to_string(), sample_case("case_bbbb2222", 2)),
        ]);
        let id = generate_case_id(&cases);
        assert!(id.starts_with("case_"));
        assert_eq!(id.len(), "case_aaaa1111".len());
        assert!(!cases.contains_key(&id));
    }

    #[test]
    fn generate_work_item_id_is_unique_within_case() {
        let mut case = sample_case("case_1", 1);
        case.work_items.push(WorkItem {
            id: "item_aaaa1111".to_string(),
            title: "existing".to_string(),
            state: WorkItemState::Pending,
            acceptance: None,
            verified_at_ms: None,
        });
        let id = generate_work_item_id(&case);
        assert!(id.starts_with("item_"));
        assert!(!case.work_items.iter().any(|item| item.id == id));
    }

    #[tokio::test]
    async fn store_round_trips_settings_and_rejects_newer_versions() {
        let user_root = std::env::temp_dir().join(format!(
            "openbitfun_the_host_store_test_{}",
            uuid::Uuid::new_v4().simple()
        ));
        let path_manager = Arc::new(
            crate::infrastructure::PathManager::with_user_root_for_tests(user_root.clone()),
        );

        let store = TheHostCaseStore::new(path_manager.clone())
            .await
            .expect("store creation must create the the_host dir");

        // A missing settings file reads as unwritten storage, not an error.
        let missing = store.load_settings().await.expect("missing settings");
        assert_eq!(missing, TheHostSettingsFile::default());
        assert_eq!(missing.quiet_window, None);

        let settings = TheHostSettingsFile {
            version: THE_HOST_SETTINGS_VERSION,
            quiet_window: Some(TheHostQuietWindow {
                enabled: true,
                start_minute: 1380,
                end_minute: 450,
            }),
        };
        store.save_settings(&settings).await.expect("save settings");

        let loaded = store.load_settings().await.expect("reload settings");
        assert_eq!(loaded.version, THE_HOST_SETTINGS_VERSION);
        assert_eq!(loaded.quiet_window, settings.quiet_window);

        // A newer format is rejected loudly and the file is left unchanged.
        let settings_path = path_manager.the_host_settings_file();
        std::fs::write(&settings_path, r#"{"version": 99}"#).expect("write a newer settings file");
        let error = store
            .load_settings()
            .await
            .expect_err("a newer settings version must be rejected");
        assert!(
            format!("{error}").contains("left unchanged"),
            "rejection names the migration contract: {error}"
        );
        assert_eq!(
            std::fs::read_to_string(&settings_path).expect("file survives"),
            r#"{"version": 99}"#,
            "the rejected file is left unchanged"
        );
    }

    #[tokio::test]
    async fn store_round_trips_cases_through_disk() {
        let user_root = std::env::temp_dir().join(format!(
            "openbitfun_the_host_store_test_{}",
            uuid::Uuid::new_v4().simple()
        ));
        let path_manager = Arc::new(
            crate::infrastructure::PathManager::with_user_root_for_tests(user_root.clone()),
        );

        let store = TheHostCaseStore::new(path_manager.clone())
            .await
            .expect("store creation must create the the_host dir");

        let missing = store.load().await.expect("missing file loads as default");
        assert!(missing.cases.is_empty());

        let mut case = sample_case("case_1", now_ms());
        case.state = WorkCaseState::Active;
        store.save_cases(vec![case.clone()]).await.expect("save");

        let loaded = store.load().await.expect("reload");
        assert_eq!(loaded.version, THE_HOST_CASES_VERSION);
        assert_eq!(loaded.cases, vec![case]);

        let _ = std::fs::remove_dir_all(&user_root);
    }

    #[tokio::test]
    async fn store_rejects_newer_ledger_without_touching_the_file() {
        let user_root = std::env::temp_dir().join(format!(
            "openbitfun_the_host_store_newer_{}",
            uuid::Uuid::new_v4().simple()
        ));
        let path_manager = Arc::new(
            crate::infrastructure::PathManager::with_user_root_for_tests(user_root.clone()),
        );
        let store = TheHostCaseStore::new(path_manager.clone())
            .await
            .expect("store");

        let file = path_manager.the_host_cases_file();
        std::fs::create_dir_all(file.parent().unwrap()).expect("dir");
        std::fs::write(&file, r#"{"version": 99, "cases": []}"#).expect("write newer file");

        let error = store
            .load()
            .await
            .expect_err("newer version must be rejected");
        assert!(error.to_string().contains("left unchanged"));
        assert_eq!(
            std::fs::read_to_string(&file).expect("file untouched"),
            r#"{"version": 99, "cases": []}"#
        );

        let _ = std::fs::remove_dir_all(&user_root);
    }

    #[tokio::test]
    async fn store_round_trips_events_through_disk() {
        let user_root = std::env::temp_dir().join(format!(
            "openbitfun_the_host_store_events_test_{}",
            uuid::Uuid::new_v4().simple()
        ));
        let path_manager = Arc::new(
            crate::infrastructure::PathManager::with_user_root_for_tests(user_root.clone()),
        );
        let store = TheHostCaseStore::new(path_manager)
            .await
            .expect("store creation must create the the_host dir");

        let missing = store
            .load_events()
            .await
            .expect("missing events file loads as empty");
        assert!(missing.is_empty());

        let event = WorkCaseEvent {
            id: "evt_aaaa1111".to_string(),
            case_id: "case_1".to_string(),
            kind: openbitfun_product_domains::the_host::WorkCaseEventKind::RunLinked,
            at_ms: 42,
            run_id: Some("session_1".to_string()),
            detail: None,
            identity: None,
        };
        store
            .save_events(&[event.clone()])
            .await
            .expect("save events");

        let loaded = store.load_events().await.expect("reload events");
        assert_eq!(loaded, vec![event]);

        let _ = std::fs::remove_dir_all(&user_root);
    }

    #[tokio::test]
    async fn store_rejects_newer_events_file_without_touching_it() {
        let user_root = std::env::temp_dir().join(format!(
            "openbitfun_the_host_store_events_newer_test_{}",
            uuid::Uuid::new_v4().simple()
        ));
        let path_manager = Arc::new(
            crate::infrastructure::PathManager::with_user_root_for_tests(user_root.clone()),
        );
        let store = TheHostCaseStore::new(path_manager.clone())
            .await
            .expect("store");

        let file = path_manager.the_host_events_file();
        std::fs::create_dir_all(file.parent().unwrap()).expect("dir");
        std::fs::write(&file, r#"{"version": 99, "events": []}"#).expect("write newer file");

        let error = store
            .load_events()
            .await
            .expect_err("newer events version must be rejected");
        assert!(error.to_string().contains("left unchanged"));
        assert_eq!(
            std::fs::read_to_string(&file).expect("file untouched"),
            r#"{"version": 99, "events": []}"#
        );

        let _ = std::fs::remove_dir_all(&user_root);
    }

    #[tokio::test]
    async fn the_host_standing_store_round_trips_registry_through_disk() {
        let user_root = std::env::temp_dir().join(format!(
            "openbitfun_the_host_store_standing_test_{}",
            uuid::Uuid::new_v4().simple()
        ));
        let path_manager = Arc::new(
            crate::infrastructure::PathManager::with_user_root_for_tests(user_root.clone()),
        );
        let store = TheHostCaseStore::new(path_manager.clone())
            .await
            .expect("store");

        let missing = store
            .load_standing_orders()
            .await
            .expect("missing registry loads as empty");
        assert!(missing.is_empty());

        let order = StandingOrder {
            id: "so_aaaa1111".to_string(),
            cron_job_id: "cron_1".to_string(),
            case_id: "case_1".to_string(),
            prompt: "keep main green".to_string(),
            schedule_ref: "every 3600000ms".to_string(),
        };
        store
            .save_standing_orders(&[order.clone()])
            .await
            .expect("save registry");

        let loaded = store.load_standing_orders().await.expect("reload registry");
        assert_eq!(loaded, vec![order]);

        let file = path_manager.the_host_standing_orders_file();
        std::fs::write(&file, r#"{"version": 99, "standingOrders": []}"#)
            .expect("write newer registry");
        let error = store
            .load_standing_orders()
            .await
            .expect_err("newer registry version must be rejected");
        assert!(error.to_string().contains("left unchanged"));

        let _ = std::fs::remove_dir_all(&user_root);
    }
}
