use super::*;

#[test]
fn profile_loader_skips_foreign_space_uses_prototypes_and_recomputes_centroid() {
    let dir = std::env::temp_dir().join(format!("mr-vp-test-{}", std::process::id()));
    let _ = std::fs::create_dir_all(&dir);
    let file = dir.join("voiceprints.json");
    let emb = vec![0.1f64; mr_ml::EMBEDDING_DIM];

    std::fs::write(
        &file,
        serde_json::to_string(&serde_json::json!({
            "version": 3,
            "embedding_space": "another-space",
            "profiles": [{"name": "Чужой", "embedding": emb.clone()}],
        }))
        .unwrap(),
    )
    .unwrap();
    assert!(read_profiles_file(&file).is_empty());

    std::fs::write(
        &file,
        serde_json::to_string(&serde_json::json!({
            "version": 3,
            "embedding_space": mr_ml::EMBEDDING_SPACE,
            "profiles": [{
                "name": "Свой",
                "prototypes": [{"id": "p1", "embedding": emb, "duration_sec": 4.0, "quality": 1.0, "created_at": "", "snippet_relpath": null}]
            }],
        }))
        .unwrap(),
    )
    .unwrap();
    let proto = read_profiles_file(&file);
    assert_eq!(
        (proto.len(), proto[0].embedding.len()),
        (1, mr_ml::EMBEDDING_DIM)
    );

    let mut a = vec![0.0f64; mr_ml::EMBEDDING_DIM];
    a[0] = 1.0;
    let mut b = vec![0.0f64; mr_ml::EMBEDDING_DIM];
    b[1] = 1.0;
    std::fs::write(
        &file,
        serde_json::to_string(&serde_json::json!({
            "version": 3,
            "embedding_space": mr_ml::EMBEDDING_SPACE,
            "profiles": [{
                "name": "Свой",
                "embedding": a.clone(),
                "samples_count": 2,
                "prototypes": [
                    {"id": "p1", "embedding": a, "duration_sec": 4.0, "quality": 1.0, "created_at": ""},
                    {"id": "p2", "embedding": b, "duration_sec": 4.0, "quality": 1.0, "created_at": ""},
                ]
            }],
        }))
        .unwrap(),
    )
    .unwrap();
    let drifted = read_profiles_file(&file);
    let _ = std::fs::remove_dir_all(&dir);
    let expected = mr_ml::weighted_centroid(&[vec![1.0, 0.0], vec![0.0, 1.0]], &[4.0, 4.0]);
    let flat: Vec<f64> = drifted[0].embedding[..2].to_vec();
    assert!(
        mr_ml::cosine_similarity(&flat, &expected) > 0.999 && (flat[0] - flat[1]).abs() < 1e-12
    );
}

#[test]
fn pick_samples_prefers_separated_voice_and_never_overhangs_short_turns() {
    let mut good = utt(10.0, 14.0, "A", 0, "чистая обособленная реплика");
    good.silhouette = 0.9;
    let mut noisy = utt(1.0, 5.0, "A", 0, "чистая обособленная реплика");
    noisy.silhouette = -0.5;
    assert_eq!(pick_samples(&[&noisy, &good], 1)[0].start, 10.0);

    let mut crumb = utt(1.0, 1.35, "A", 0, "да");
    crumb.silhouette = 1.0;
    let mut extractable = utt(5.0, 5.45, "A", 0, "хорошо");
    extractable.silhouette = -0.4;
    let bounded = utt(10.0, 13.96, "A", 0, "чистая обособленная реплика");
    let tiny = utt(10.006, 10.306, "A", 0, "угу");
    let micro = utt(12.0, 12.05, "A", 0, "а");
    for u in [&crumb, &extractable, &bounded, &tiny, &micro] {
        let s = &pick_samples(&[u], 1)[0];
        assert!(s.start >= u.start && s.end <= u.end && s.dur <= u.end - u.start + 1e-9);
    }
    let ranked = pick_samples(&[&crumb, &extractable], 2);
    assert_eq!((ranked[0].start, ranked[1].start), (5.0, 1.0));
}

#[test]
fn short_cluster_is_candidate_for_profile_match() {
    let label_of = HashMap::from([(0, 0), (1, 0), (2, 1), (3, 1)]);
    let embs = vec![
        Some(vec![1.0, 0.0]),
        Some(vec![1.0, 0.0]),
        Some(vec![0.0, 1.0]),
        None,
    ];
    let eligible = eligible_clusters(&[0, 1], &label_of, &embs, &[1.5, 1.5, 1.0, 4.0]);
    assert_eq!(
        eligible.iter().map(|&(i, _)| i).collect::<Vec<_>>(),
        vec![0, 1]
    );
    assert!((eligible[0].1 - 3.0).abs() < 1e-9 && (eligible[1].1 - 1.0).abs() < 1e-9);
    assert_eq!(
        eligible_clusters(&[0, 1], &label_of, &embs, &[1.5, 1.5, 2.4, 4.0]).len(),
        2
    );
}

#[test]
fn reassign_short_replies_checks_neighbor_consistency() {
    let utterances = vec![
        utt(0.0, 2.0, "A", 0, "нейтральная тестовая фраза"),
        utt(2.2, 2.7, "A", 0, "да"),
        utt(2.9, 5.0, "A", 0, "нейтральная тестовая фраза"),
        utt(10.0, 12.0, "A", 0, "нейтральная тестовая фраза"),
    ];
    let quals = [1.0; 4];

    let mut weak_labels = HashMap::from([(0, 0), (1, 1), (2, 0), (3, 1)]);
    reassign_short_replies(
        &utterances,
        &[
            Some(vec![1.0, 0.0]),
            Some(vec![1.0, 0.0]),
            Some(vec![1.0, 0.0]),
            Some(vec![-1.0, 0.0]),
        ],
        &[2.0, 0.5, 2.1, 2.0],
        &quals,
        &mut weak_labels,
    );
    assert_eq!(weak_labels[&1], 0);

    let mut conf_labels = HashMap::from([(0, 0), (1, 1), (2, 0)]);
    reassign_short_replies(
        &utterances[..3],
        &[
            Some(vec![0.0, 1.0]),
            Some(vec![1.0, 0.0]),
            Some(vec![0.0, 1.0]),
        ],
        &[2.0, 0.5, 2.1],
        &[1.0; 3],
        &mut conf_labels,
    );
    assert_eq!(conf_labels[&1], 1);

    let mut diff_labels = HashMap::from([(0, 0), (1, 2), (2, 1), (3, 2)]);
    reassign_short_replies(
        &utterances,
        &[
            Some(vec![1.0, 0.0]),
            Some(vec![1.0, 0.0]),
            Some(vec![0.0, 1.0]),
            Some(vec![0.0, -1.0]),
        ],
        &[2.0, 0.5, 2.1, 2.0],
        &quals,
        &mut diff_labels,
    );
    assert_eq!(diff_labels[&1], 2);
}
