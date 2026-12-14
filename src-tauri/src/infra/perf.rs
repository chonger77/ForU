//! 性能回归基准（仅测试期编译）。
//!
//! 目的：为「算法 / 计算密集型」与「数据库 / SQL」两条优化线提供可复现的前后对比数据，
//! 并在 CI / 本地 `cargo test --release` 时作为**性能护栏**运行——当热点路径退化到
//! 不可接受的程度时直接让测试失败，避免性能债悄悄回流。
//!
//! 测量方式：`cargo test --manifest-path src-tauri/Cargo.toml --release perf -- --nocapture`
//! 阈值刻意放宽（约为实测基线的数倍），只拦截数量级级别的退化，不做亚毫秒抖动判定。

#[cfg(test)]
mod tests {
    use crate::infra::attachment;
    use crate::infra::migrations;
    use crate::infra::store;
    use rusqlite::Connection;
    use std::time::Instant;

    /// 性能护栏。
    ///
    /// debug 构建比 release 慢一个数量级以上（哈希与分配密集路径尤其明显），
    /// 因此 debug 下只放宽阈值用于拦截数量级级别的退化，release 下用严格值。
    fn guard(name: &str, ms: f64, release_limit: f64) {
        let limit = if cfg!(debug_assertions) {
            release_limit * 20.0
        } else {
            release_limit
        };
        assert!(
            ms < limit,
            "{name} 耗时 {ms:.2}ms 超过护栏 {limit:.0}ms —— 热点路径退化"
        );
    }

    /// 构造一段有区分度的中文技术文本，避免所有分块退化成相同内容。
    fn corpus_text(chars: usize) -> String {
        let seed = "本地大模型桌面客户端通过统一的引擎适配层接入 Ollama 与 llama.cpp 推理服务，附件索引采用字符三元组词袋与哈希向量混合召回。";
        let mut out = String::with_capacity(chars + seed.len());
        let mut i = 0usize;
        while out.chars().count() < chars {
            out.push_str(seed);
            out.push_str(&format!(" 段落编号 {}", i));
            out.push_str("。");
            i += 1;
        }
        out
    }

    fn seeded() -> Connection {
        let mut conn = Connection::open_in_memory().unwrap();
        conn.pragma_update(None, "foreign_keys", "ON").unwrap();
        migrations::run(&mut conn).unwrap();
        conn
    }

    /// 基准 1：RAG 召回端到端耗时（真实形态：会话内已入库大量分块）。
    #[test]
    fn perf_rag_search_over_large_session() {
        let conn = seeded();
        let session = store::create_session(&conn, "perf", None).unwrap();
        let att = crate::types::AttachmentRecord {
            id: uuid::Uuid::new_v4().to_string(),
            session_id: session.id.clone(),
            name: "perf.txt".into(),
            path: "/tmp/perf.txt".into(),
            mime: "text/plain".into(),
            size_bytes: 0,
            created_at: 1,
            chunk_count: 0,
        };
        store::insert_attachment(&conn, &att).unwrap();

        // 约 1000 个分块，接近一次大附件导入后的真实规模。
        let text = corpus_text(700_000);
        let chunks = attachment::chunk_text(&text);
        let t0 = Instant::now();
        for (ord, chunk) in chunks.iter().enumerate() {
            let emb = attachment::hash_embedding(chunk);
            store::insert_chunk(&conn, &att.id, &session.id, ord as i64, chunk, Some(&emb)).unwrap();
        }
        let ingest_ms = t0.elapsed().as_secs_f64() * 1000.0;
        let n = chunks.len();
        assert!(n >= 800, "基准样本量不足: {n}");

        // 预热，避免把首次分配计入。
        let _ = store::search_chunks(&conn, &session.id, "引擎 适配层 推理服务", 4).unwrap();

        let t1 = Instant::now();
        let mut hits = 0usize;
        for _ in 0..5 {
            let rows = store::search_chunks(&conn, &session.id, "引擎 适配层 推理服务", 4).unwrap();
            hits = rows.len();
        }
        let search_ms = t1.elapsed().as_secs_f64() * 1000.0 / 5.0;

        println!(
            "[perf] RAG 召回: chunks={n} ingest={ingest_ms:.1}ms search_avg={search_ms:.2}ms hits={hits}"
        );
        // 护栏：单次召回必须在 50ms 内完成（基线约 1~3ms，留足余量防抖动）。
        guard("RAG 召回", search_ms, 50.0);
    }

    /// 基准 2：分词 / 向量化的纯计算吞吐。
    #[test]
    fn perf_trigram_and_embedding_throughput() {
        let text = corpus_text(80_000);
        let _ = attachment::trigram_counts(&text);

        let t0 = Instant::now();
        let grams = attachment::trigram_counts(&text);
        let t1 = Instant::now();
        let _emb = attachment::hash_embedding(&text);
        let t2 = Instant::now();

        let trigram_ms = t1.duration_since(t0).as_secs_f64() * 1000.0;
        let embed_ms = t2.duration_since(t1).as_secs_f64() * 1000.0;
        println!(
            "[perf] 计算: chars={} grams={} trigram={trigram_ms:.2}ms hash_embedding={embed_ms:.2}ms",
            text.chars().count(),
            grams.len()
        );
        guard("trigrams", trigram_ms, 50.0);
        guard("hash_embedding", embed_ms, 50.0);
    }

    /// 基准 3：SQLite 会话列表查询（含消息计数与最后一条内容子查询）。
    #[test]
    fn perf_session_list_query() {
        let conn = seeded();
        let text = corpus_text(200_000);
        let body: String = text.chars().take(400).collect();
        for i in 0..200 {
            let s = store::create_session(&conn, &format!("会话 {i}"), None).unwrap();
            for m in 0..5 {
                let msg = crate::types::MessageRecord {
                    id: uuid::Uuid::new_v4().to_string(),
                    session_id: s.id.clone(),
                    role: if m % 2 == 0 { "user".into() } else { "assistant".into() },
                    content: body.clone(),
                    token_count: Some(100),
                    created_at: 1000 + i as i64 * 10 + m,
                    tool_calls_json: None,
                    thinking: None,
                    images_json: None,
                    attachment_ids_json: None,
                    model: None,
                    elapsed_ms: None,
                };
                store::insert_message(&conn, &msg).unwrap();
            }
        }

        let t0 = Instant::now();
        let rows = store::list_sessions(&conn, None).unwrap();
        let list_ms = t0.elapsed().as_secs_f64() * 1000.0;

        let t1 = Instant::now();
        let hits = store::list_sessions(&conn, Some("引擎")).unwrap();
        let search_ms = t1.elapsed().as_secs_f64() * 1000.0;

        println!(
            "[perf] 会话列表: sessions={} list={list_ms:.2}ms search={search_ms:.2}ms hits={}",
            rows.len(),
            hits.len()
        );
        guard("会话列表查询", list_ms, 300.0);
        guard("会话搜索查询", search_ms, 500.0);
    }

    /// 基准 4：本地模型目录扫描（多层嵌套 + 隐藏目录 + 大型 bundle）。
    #[test]
    fn perf_model_scan() {
        use crate::infra::scanner;
        let root = std::env::temp_dir().join(format!("foru-perf-scan-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        // 模拟真实模型库：多层目录 + 大量 gguf + 若干含大量分片的 MLX bundle。
        // bundle 里文件多、层级深，重复遍历目录的代价在这里最明显。
        for d in 0..6 {
            let dir = root.join(format!("org-{d}"));
            std::fs::create_dir_all(&dir).unwrap();
            for f in 0..40 {
                std::fs::write(
                    dir.join(format!("model-{d}-{f}-Q4_K_M.gguf")),
                    vec![0u8; 64],
                )
                .unwrap();
            }
        }
        for b in 0..3 {
            let dir = root.join(format!("mlx-bundle-{b}"));
            std::fs::create_dir_all(&dir).unwrap();
            std::fs::write(dir.join("config.json"), b"{}").unwrap();
            std::fs::write(dir.join("model.safetensors"), vec![0u8; 128]).unwrap();
            std::fs::write(dir.join("model.npz"), vec![0u8; 128]).unwrap();
            // 每个 bundle 额外 60 个分片文件，逼近真实 MLX 仓库的目录规模。
            for f in 0..60 {
                std::fs::write(
                    dir.join(format!("model-{:05}-of-00060.safetensors", f)),
                    vec![0u8; 32],
                )
                .unwrap();
            }
        }
        // 隐藏目录：原实现不下钻，但体积统计会计入。
        let hidden = root.join(".cache");
        std::fs::create_dir_all(&hidden).unwrap();
        std::fs::write(hidden.join("junk.gguf"), vec![0u8; 16]).unwrap();

        let _ = scanner::scan_models(&root).unwrap();
        let t0 = Instant::now();
        let models = scanner::scan_models(&root).unwrap();
        let scan_ms = t0.elapsed().as_secs_f64() * 1000.0;
        println!("[perf] 模型扫描: models={} scan={scan_ms:.2}ms", models.len());
        let _ = std::fs::remove_dir_all(&root);
        guard("模型扫描", scan_ms, 500.0);
    }
}
