use std::fs;
use std::io::{Cursor, Write};
use std::sync::Arc;

use crate::clipboard::TextPayload;
use crate::db::models::ClipboardSubKind;
use crate::db::sync_scope::SyncCategory;
use crate::db::test_support::memory_pool;
use crate::settings::Settings;

use super::config::{generate_token, matches_rule, Peer};
use super::*;

#[test]
fn portable_device_configuration_restores_rules_and_peers_without_copying_receiver_identity() {
    let mut source = Config {
        token: generate_token(),
        ..Config::default()
    };
    let peer_token = generate_token();
    let input = serde_json::from_value(serde_json::json!({
        "id": null, "name": "Remote test PC", "address": "http://192.168.1.21:43400",
        "token": peer_token,
    }))
    .unwrap();
    source.save_peer(input).unwrap();
    source.preferences = Preferences {
        receive_enabled: true,
        port: 43400,
        auto_copy: true,
        mode: PushMode::Categories,
        categories: vec![SyncCategory::Html],
        target: Some(source.peers[0].id.clone()),
    };
    let source_token = source.token.clone();
    let source_peer_id = source.peers[0].id.clone();
    let file = serde_json::to_value(PortableDeviceConfig::from(source)).unwrap();
    assert!(file.get("receiveEnabled").is_none());
    assert!(!file.to_string().contains(&source_token));

    let mut target = Config {
        token: generate_token(),
        ..Config::default()
    };
    let target_token = target.token.clone();
    target
        .apply_portable(serde_json::from_value(file.clone()).unwrap())
        .unwrap();
    target.validate_preferences(&target.preferences).unwrap();
    assert!(!target.preferences.receive_enabled);
    assert_eq!(target.token, target_token);
    assert_eq!(target.preferences.port, 43400);
    assert_eq!(target.preferences.categories, [SyncCategory::Html]);
    assert_eq!(
        target.preferences.target.as_deref(),
        Some(source_peer_id.as_str())
    );
    assert_eq!(target.peers[0].token, peer_token);

    let mut duplicate = file;
    let peers = duplicate["peers"].as_array_mut().unwrap();
    peers.push(peers[0].clone());
    assert!(matches!(
        target.apply_portable(serde_json::from_value(duplicate).unwrap()),
        Err(Error::InvalidSettings)
    ));
    assert_eq!(target.peers.len(), 1);
}

#[test]
fn automatic_modes_match_their_trigger_and_skip_sensitive_and_received_items() {
    let temp = tempfile::tempdir().unwrap();
    let store = ImageStore::for_test(temp.path().join("images"));
    let settings = Settings::default().clipboard;
    let mut item = build_item_with_settings(
        &store,
        &ClipboardPayload::Text(TextPayload {
            text: "https://example.test/clip".into(),
            html: None,
            rtf: None,
        }),
        &settings.capture,
        &settings.sensitive,
        false,
    )
    .unwrap()
    .unwrap();
    let mut preferences = Preferences::default();
    assert!(!matches_rule(&preferences, Trigger::Capture, &item));
    assert!(!matches_rule(&preferences, Trigger::Favorite, &item));

    preferences.mode = PushMode::Favorites;
    assert!(!matches_rule(&preferences, Trigger::Favorite, &item));
    item.is_favorite = true;
    assert!(matches_rule(&preferences, Trigger::Favorite, &item));
    assert!(!matches_rule(&preferences, Trigger::Capture, &item));

    preferences.mode = PushMode::Categories;
    preferences.categories = vec![SyncCategory::Url];
    assert!(matches_rule(&preferences, Trigger::Capture, &item));
    assert!(!matches_rule(&preferences, Trigger::Favorite, &item));
    preferences.categories = vec![SyncCategory::Html];
    assert!(!matches_rule(&preferences, Trigger::Capture, &item));
    item.sub_kind = Some(ClipboardSubKind::Html);
    assert!(matches_rule(&preferences, Trigger::Capture, &item));
    item.sub_kind = Some(ClipboardSubKind::Rtf);
    assert!(!matches_rule(&preferences, Trigger::Capture, &item));
    preferences.categories = vec![SyncCategory::PlainText];
    item.sub_kind = Some(ClipboardSubKind::Code);
    assert!(!matches_rule(&preferences, Trigger::Capture, &item));
    item.sub_kind = None;
    assert!(matches_rule(&preferences, Trigger::Capture, &item));

    preferences.mode = PushMode::Files;
    assert!(!matches_rule(&preferences, Trigger::Capture, &item));
    item.kind = ClipboardKind::Files;
    assert!(matches_rule(&preferences, Trigger::Capture, &item));
    item.is_sensitive = true;
    assert!(!matches_rule(&preferences, Trigger::Capture, &item));
    item.is_sensitive = false;
    item.source_app_id = Some(format!("{SOURCE_PREFIX}test-device"));
    assert!(!matches_rule(&preferences, Trigger::Capture, &item));
}

#[test]
fn automatic_rules_require_a_saved_local_destination() {
    let mut config = Config::default();
    let mut prefs = Preferences {
        mode: PushMode::Categories,
        ..Preferences::default()
    };
    assert!(matches!(
        config.validate_preferences(&prefs),
        Err(Error::MissingDevice)
    ));
    let input = |address: &str| {
        serde_json::from_value::<PeerInput>(serde_json::json!({
            "id": null, "name": "Test PC", "address": address, "token": generate_token(),
        }))
        .unwrap()
    };
    assert!(matches!(
        config.save_peer(input("http://203.0.113.12:41234")),
        Err(Error::InvalidAddress)
    ));
    config
        .save_peer(input("http://192.168.1.12:41234"))
        .unwrap();
    let target = config.peers[0].id.clone();
    prefs.target = Some(target.clone());
    assert!(config.validate_preferences(&prefs).is_ok());
    prefs.categories.clear();
    assert!(matches!(
        config.validate_preferences(&prefs),
        Err(Error::InvalidSettings)
    ));
    config.preferences = prefs;
    config.remove_peer(&target);
    assert_eq!(config.preferences.mode, PushMode::Manual);
    assert!(config.preferences.target.is_none());
}

#[test]
fn saved_device_rules_expand_old_group_values() {
    let saved: Preferences = serde_json::from_value(serde_json::json!({
        "mode": "categories",
        "categories": ["richText", "link"],
    }))
    .unwrap();
    assert_eq!(
        saved.categories,
        [SyncCategory::Html, SyncCategory::Url, SyncCategory::Rtf]
    );
}

#[tokio::test]
async fn loopback_accepts_text_image_and_file_with_authenticated_receipts() {
    let temp = tempfile::tempdir().unwrap();
    let downloads = temp.path().join("downloads");
    let store = ImageStore::for_test(temp.path().join("images"));
    let pool = memory_pool().await;
    let listener = TcpListener::bind((Ipv4Addr::LOCALHOST, 0)).await.unwrap();
    let port = listener.local_addr().unwrap().port();
    let token = generate_token();

    let receiver_pool = pool.clone();
    let receiver_token = token.clone();
    let receiver_store = store.clone();
    let receiver = tokio::spawn(async move {
        let settings = Settings::default().clipboard;
        let receipts = Arc::new(Mutex::new(VecDeque::new()));
        for _ in 0..6 {
            let (stream, _) = listener.accept().await.unwrap();
            let handler = service_fn(|request: Request<Incoming>| async {
                assert_eq!(request.uri().path(), RECEIVE_PATH);
                let result = accept_body(
                    request.into_body(),
                    &receiver_token,
                    &receipts,
                    |header, bytes| {
                        let (receiver_store, settings, downloads, receiver_pool) =
                            (&receiver_store, &settings, &downloads, &receiver_pool);
                        async move {
                            let (item, formats, download) = prepare_received(
                                receiver_store,
                                settings,
                                downloads,
                                header.kind,
                                bytes,
                            )?;
                            let stored = items::upsert_item(receiver_pool, &item)
                                .await
                                .map_err(Error::internal)?;
                            if !stored.deduplicated {
                                formats::insert_item_formats(receiver_pool, &stored.id, &formats)
                                    .await
                                    .map_err(Error::internal)?;
                            }
                            if let Some(download) = download {
                                let _ = download.keep();
                            }
                            Ok(Ack::Received)
                        }
                    },
                )
                .await;
                Ok::<_, Infallible>(match result {
                    Ok(bytes) => response(StatusCode::OK, bytes),
                    Err(error) => response(error.status(), Bytes::new()),
                })
            });
            http1::Builder::new()
                .keep_alive(false)
                .serve_connection(TokioIo::new(stream), handler)
                .await
                .unwrap();
        }
    });

    let client = reqwest::Client::builder()
        .no_proxy()
        .timeout(Duration::from_secs(5))
        .build()
        .unwrap();
    let peer = Peer {
        id: "receiver".into(),
        name: "Receiver".into(),
        address: format!("http://127.0.0.1:{port}{RECEIVE_PATH}"),
        token: token.clone(),
    };
    let send = |kind, data: Vec<u8>| {
        let (peer, client) = (peer.clone(), client.clone());
        async move {
            let header = Header::new(kind, "Sender".into());
            let packet = wire::request(&header, &data, &peer.token).unwrap();
            assert!(matches!(
                wire::send(&client, &peer, &header, packet).await,
                Ok(Ack::Received)
            ));
        }
    };
    send(Kind::Test, Vec::new()).await;

    let text = Header::new(Kind::Text, "Sender".into());
    let bytes = br#"{"text":"device test","html":"<b>device test</b>","rtf":null}"#;
    let packet = wire::request(&text, bytes, &token).unwrap();
    for _ in 0..2 {
        assert!(matches!(
            wire::send(&client, &peer, &text, packet.clone()).await,
            Ok(Ack::Received)
        ));
    }
    let bad_packet = wire::request(&text, bytes, &generate_token()).unwrap();
    assert!(matches!(
        wire::send(&client, &peer, &text, bad_packet).await,
        Err(Error::InvalidToken)
    ));

    let mut png = Cursor::new(Vec::new());
    image::RgbaImage::from_pixel(3, 2, image::Rgba([50, 100, 200, 255]))
        .write_to(&mut png, image::ImageFormat::Png)
        .unwrap();
    let png = png.into_inner();
    send(Kind::Image, png.clone()).await;

    let mut zip = zip::ZipWriter::new(Cursor::new(Vec::new()));
    zip.start_file(
        "folder/document.txt",
        zip::write::SimpleFileOptions::default().compression_method(zip::CompressionMethod::Stored),
    )
    .unwrap();
    zip.write_all(b"original file bytes").unwrap();
    send(Kind::Files, zip.finish().unwrap().into_inner()).await;
    receiver.await.unwrap();

    let rows = sqlx::query_as::<_, (String, String, i64)>(
        "SELECT kind, content, use_count FROM clipboard_items ORDER BY kind",
    )
    .fetch_all(&pool)
    .await
    .unwrap();
    assert_eq!(rows.len(), 3);
    assert_eq!(rows[0].0, "files");
    assert_eq!(
        fs::read(Path::new(&rows[0].1).join("document.txt")).unwrap(),
        b"original file bytes"
    );
    assert_eq!(rows[1].0, "image");
    assert_eq!(fs::read(store.origin_path(&rows[1].1)).unwrap(), png);
    assert_eq!(rows[2].0, "text");
    assert!(rows[2].1.contains("device test"));
    assert_eq!(rows[2].2, 1);
}
