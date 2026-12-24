use super::*;

mod hotwords;
mod media_range;
mod people;
mod recordings_delete;
mod recordings_list;
mod rename_and_modes;
mod static_ui;
mod summary_catalog;
mod system_endpoints;
mod upload_metrics;
mod video;
mod voicepacks;
mod voiceprints;

#[test]
fn restored_endpoints_roundtrip() {
    let srv = TestServer::start("live", "rec");
    let rec = &srv.save_dir;

    static_ui::static_ui(&srv);
    let uploaded = upload_metrics::upload_metrics(&srv, rec);
    let item = recordings_list::recordings_list(&srv, uploaded.saved_name);
    media_range::media_range(&srv, uploaded.fname_enc, &uploaded.bytes);
    rename_and_modes::rename_and_modes(&srv, rec, &item, uploaded.saved_name);
    summary_catalog::summary_catalog(&srv);
    hotwords::hotwords(&srv);
    system_endpoints::system_endpoints(&srv);
    people::people(&srv);
    voiceprints::voiceprints(&srv, rec);
    voicepacks::voicepacks(&srv);
    recordings_delete::recordings_delete(&srv, rec);
    video::video(&srv, rec);
}
