pub mod capability;
pub mod history;
pub mod local_ports;
pub mod scheduler;
pub mod server;
pub mod service;
pub mod stats;

pub use capability::{assert_key_gateway_supported, detect_kiro_capability};
pub use history::{
    add_point, clear_gateway_history, flush_gateway_history, get_all_totals, get_points,
    get_totals, prune_gateway_history, set_totals,
};
pub use local_ports::release_ports;
pub use server::{
    fetch_account_info, fetch_models, gateway_running, get_gateway_observation,
    get_key_usage_api_type, set_gateway_retry_policy, set_key_usage_api_type, start_gateway,
    stop_gateway, AccountInfo, FetchedModels, KeyCredential, KeyGatewayObservation, KeyProvider,
    ObservationCallback, RegionProvider,
};
pub use service::{
    add_key, configure_gateway, delete_key, disable_gateway, enable_gateway, get_gateway_status,
    import_keys, initialize_key_service, inspect_gateway_conflict, list_key_model_details,
    list_key_models, load_keys, record_chat_test_result, select_key, set_key_groups,
    set_keys_group, set_keys_note, set_keys_trashed, shutdown_key_service_sync, sync_key,
    sync_key_entry, update_key, update_key_region, ImportKeysResult, KeyDataStatusResult,
    SyncKeyEntryResult,
};
pub use stats::{
    clear_rpm_windows, create_usage_collector, discard_gateway_stats, get_gateway_stats,
    record_request, record_response, reset_gateway_stats, ChatStreamFormat, UsageCollector,
};
