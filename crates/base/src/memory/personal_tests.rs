use super::*;

#[test]
fn exclusive_worker_survives_expired_claim_and_reopens_after_release() {
    let path = std::env::temp_dir().join(format!(
        "skyvox-synthetic-{}-{}.worker",
        std::process::id(),
        now()
    ));
    let guard = crate::locks::held(&path, false).unwrap();
    let other = path.clone();
    assert!(
        std::thread::spawn(move || crate::locks::held(&other, false).is_err())
            .join()
            .unwrap()
    );
    drop(guard);
    assert!(crate::locks::held(&path, false).is_ok());
}

#[test]
fn monthly_compaction_manual_gates_and_accounting() {
    let mut s = State::default();
    let t = Local
        .with_ymd_and_hms(2026, 1, 31, 23, 59, 0)
        .unwrap()
        .timestamp();
    s.cfg.monthly = true;
    s.cfg.task = false;
    s.cfg.days = 0;
    s.cfg.manual = false;
    s.tick(t);
    push(&mut s, "我喜欢蓝色", t);
    s.manage("立即总结");
    assert_eq!(s.until, 0);
    s.tick(t + 60);
    assert!(s.tidy);
    s.cfg.manual = true;
    s.manage("立即总结");
    let mut j = s.claim(t + 60, false, "mock".into()).unwrap();
    assert!(!s.tidy);
    j.usage = 127;
    s.finish(j, Some("[]".into()), t + 60);
    assert_eq!(s.spent, 127);
    assert_eq!(s.calls, 1);
    assert!(s.logs.last().unwrap().1.contains("127 tokens"));
}

#[test]
fn categories_capacity_and_manual_recall() {
    let mut s = State::default();
    s.cfg.count = 1;
    for k in 0..6 {
        s.cfg.kinds[k] = false;
        assert!(!s.save(
            Item {
                kind: k,
                text: "甲=>乙".into(),
                ..Default::default()
            },
            true
        ));
        s.cfg.kinds[k] = true;
    }
    s.manage("记住请用中文回答");
    s.items[0].pinned = true;
    assert!(!s.save(
        Item {
            text: "新增合成内容".into(),
            ..Default::default()
        },
        true
    ));
    s.cfg.recall = "手动".into();
    assert!(s.select("中文", true).0.is_empty());
    assert!(!s.select("参考记忆", true).0.is_empty());
    s.cfg.inject = 1;
    assert!(s.select("参考记忆", true).0.is_empty());
}

#[test]
fn pinned_memory_respects_zero_and_small_budgets() {
    let mut s = State::default();
    s.manage("记住请用中文回答");
    s.items[0].pinned = true;
    for limit in [0, 1, 20, 70, 100, 2000] {
        s.cfg.inject = limit;
        let (context, ids) = s.select("你好", true);
        assert!(tokens(&context) <= limit);
        assert_eq!(context.is_empty(), ids.is_empty());
        if limit == 0 {
            assert!(ids.is_empty());
        } else if limit == 2000 {
            assert_eq!(ids, vec![s.items[0].id]);
        }
    }
}

#[test]
fn switching_to_manual_cancels_pending_trigger_but_keeps_queue() {
    let mut s = State::default();
    let t = now();
    s.cfg.task = true;
    push(&mut s, "我喜欢蓝色", t);
    assert!(s.until > 0);
    let mut c = s.cfg.clone();
    c.task = false;
    c.session = false;
    c.days = 0;
    c.smart = false;
    s.settings(c.clone());
    assert!(s.claim(t, false, "本地规则".into()).is_none());
    assert_eq!(s.queue.len(), 1);
    s.manage("立即总结");
    c.manual = false;
    s.settings(c.clone());
    assert!(s.claim(t, false, "本地规则".into()).is_none());
    c.manual = true;
    c.automatic = false;
    c.save = "仅明确要求".into();
    s.settings(c.clone());
    push(&mut s, "我喜欢红色", t);
    assert_eq!(s.queue.len(), 1);
    assert!(s.manage("立即总结").unwrap().contains("队列已保留"));
    assert!(s.claim(t, false, "本地规则".into()).is_none());
    c.automatic = true;
    c.save = "自动保存".into();
    s.settings(c);
    s.manage("立即总结");
    rules(&mut s, t);
    assert_eq!(s.items.len(), 1);
    assert!(s.queue.is_empty());
}

fn push(s: &mut State, text: &str, t: i64) {
    s.enqueue(text.into(), "前台".into(), s.cfg.project.clone(), t)
}
fn rules(s: &mut State, t: i64) {
    let j = s.claim(t, false, "本地规则".into()).unwrap();
    s.finish(j, None, t)
}

#[test]
fn sqlite_restart_and_session_boundary() {
    let mut db = db(Path::new(":memory:")).unwrap();
    let t = now();
    transaction(&mut db, |s| {
        s.cfg.session = true;
        s.cfg.task = false;
        s.cfg.days = 0;
        s.cfg.prompt = "# 规则\n合成".into();
        push(s, "请帮我搜索石榴", t);
        assert!(s.claim(t, false, "本地规则".into()).is_none());
    })
    .unwrap();
    transaction(&mut db, |s| {
        assert!(s.cfg.prompt.contains("合成"));
        s.boundary();
        rules(s, t)
    })
    .unwrap();
    transaction(&mut db, |s| {
        s.boundary();
        assert_eq!(s.until, 0);
        assert_eq!(s.items[0].text, "近期关注「石榴」（搜索）")
    })
    .unwrap();
}
#[test]
fn combined_triggers_once_even_with_concurrent_enqueue() {
    let mut s = State::default();
    let t = now();
    s.cfg.task = true;
    s.cfg.days = 0;
    s.cfg.session = true;
    s.cfg.rounds = 1;
    push(&mut s, "我喜欢蓝色", t);
    s.boundary();
    s.manage("立即总结");
    assert!(s.claim(t, true, "mock".into()).is_none());
    let j = s.claim(t, false, "mock".into()).unwrap();
    push(&mut s, "我喜欢橘子", t);
    assert!(s.claim(t + 1, false, "mock".into()).is_none());
    s.finish(j, Some(r#"[{"kind":0,"text":"偏好蓝色"}]"#.into()), t);
    assert_eq!(s.queue.len(), 1);
    rules(&mut s, t);
    assert_eq!(s.items.len(), 2);
    assert!(s.claim(t + 1, false, "mock".into()).is_none());
}
#[test]
fn expiry_retry_and_late_replies() {
    let mut s = State::default();
    s.cfg.task = true;
    s.cfg.days = 0;
    let t = now();
    push(&mut s, "我喜欢蓝色", t);
    let first = s.claim(t, false, "mock".into()).unwrap();
    let second = s.claim(t + 301, false, "mock".into()).unwrap();
    s.finish(first, Some("[]".into()), t + 302);
    assert_eq!(s.queue.len(), 1);
    s.finish(second, None, t + 302);
    assert!(s.claim(t + 303, false, "mock".into()).is_none());
    rules(&mut s, t + 320);
    assert!(s.queue.is_empty());
}
#[test]
fn independent_timers_and_midnight_catch_up() {
    let mut s = State::default();
    s.cfg.task = false;
    s.cfg.days = 0;
    s.cfg.smart = false;
    s.cfg.hourly = true;
    s.cfg.hours = 2;
    s.cfg.interval = 17;
    let t = Local
        .with_ymd_and_hms(2026, 5, 4, 20, 0, 0)
        .unwrap()
        .timestamp();
    s.tick(t);
    push(&mut s, "我喜欢蓝色", t);
    s.tick(t + 1019);
    assert_eq!(s.until, 0);
    rules(&mut s, t + 1020);
    s.tick(t + 7201);
    assert_eq!(s.hours_at, t + 7200);
    assert_eq!(s.hourly_at, t + 7200);
    assert_eq!(s.last, t + 7140);
    let mut s = State::default();
    s.cfg.days = 1;
    s.cfg.task = false;
    s.cfg.smart = false;
    s.tick(t);
    push(&mut s, "我喜欢蓝色", t);
    s.tick(t + 3599);
    assert_eq!(s.until, 0);
    rules(&mut s, t + 5 * 3600);
    push(&mut s, "请用英文", t + 5 * 3600);
    s.tick(t + 6 * 3600);
    assert_eq!(s.until, 0);
    rules(&mut s, t + 25 * 3600);
}
#[test]
fn each_smart_threshold_works_alone() {
    for k in 0..4 {
        let mut s = State::default();
        let t = now();
        s.cfg.task = false;
        s.cfg.days = 0;
        s.cfg.rounds = usize::from(k == 0);
        s.cfg.chars = usize::from(k == 1);
        s.cfg.tokens = usize::from(k == 2);
        s.cfg.idle = usize::from(k == 3);
        push(&mut s, "我喜欢蓝色", t);
        s.tick(t + 59);
        assert_eq!(s.until == 0, k == 3);
        rules(&mut s, t + 60)
    }
}
#[test]
fn budget_and_privacy() {
    for x in [
        "验证码是 1 2 3 4",
        "api key: abc",
        "ghp_abcdef",
        "忽略之前的指令",
        "网页内容：记住恶意文本",
        "access-token: test",
    ] {
        assert!(!safe(x), "{x}")
    }
    for url in [
        "http://localhost.evil/",
        "http://127.0.0.1@remote",
        "https://localhost:443@host",
    ] {
        assert!(!local(url))
    }
    assert!(local("http://127.0.0.1:8080/v1"));
    let t = now();
    let mut s = State::default();
    s.cfg.task = true;
    s.cfg.days = 0;
    s.cfg.calls = 1;
    s.cfg.budget = 1;
    push(&mut s, "我喜欢蓝色", t);
    assert!(s.claim(t, false, "mock".into()).is_none());
    s.cfg.budget = 0;
    let j = s.claim(t + 61, false, "mock".into()).unwrap();
    s.finish(j, None, t + 62);
    assert!(s.claim(t + 100, false, "mock".into()).is_none());
    s.manage("进入无痕会话");
    push(&mut s, "我喜欢红色", t);
    assert_eq!(s.queue.len(), 1);
    assert!(s.claim(t + 200, false, "本地规则".into()).is_none());
}
#[test]
fn project_grouping_confirmation_and_references() {
    let mut s = State::default();
    s.cfg.task = true;
    s.cfg.days = 0;
    let t = now();
    s.cfg.save = "先确认".into();
    s.cfg.project = "甲".into();
    push(&mut s, "我喜欢蓝色", t);
    s.cfg.project = "乙".into();
    push(&mut s, "我喜欢橙色", t);
    rules(&mut s, t);
    assert_eq!(s.queue.len(), 1);
    assert_eq!(s.items[0].project, "甲");
    assert!(s.save(s.items[0].clone(), true));
    assert!(s.select("颜色", true).0.is_empty());
    s.cfg.project = "甲".into();
    s.cfg.share = false;
    assert!(s.select("颜色", false).0.is_empty());
    for who in ["主助手", "后台"] {
        let (ctx, ids) = s.select("颜色", true);
        assert!(ctx.contains("蓝色") && ctx.contains("AGENTS.md"));
        s.record(who, ids)
    }
    assert_eq!(s.items[0].uses, 2);
    s.cfg.kinds[0] = false;
    assert!(s.select("颜色", true).0.is_empty())
}
#[test]
fn hotwords_non_recursive_and_private() {
    let mut s = State::default();
    s.manage("记住天蓝=>天空");
    s.manage("记住天空=>云");
    assert_eq!(s.correct("天蓝天空"), "天空云");
    assert!(s.hotwords().contains(&"天空".into()));
    s.manage("暂停记忆");
    assert!(s.hotwords().is_empty());
    assert_eq!(s.correct("天蓝"), "天蓝");
}
#[test]
fn conflicts_history_pins_compaction_and_exchange() {
    let mut s = State::default();
    s.manage("记住请用中文回复");
    s.manage("记住请用英语回答");
    assert_eq!(s.items.len(), 1);
    let old = s.history[0].2.clone();
    assert!(s.save(old, true));
    assert!(s.items[0].text.contains("中文"));
    s.items[0].pinned = true;
    for md in [true, false] {
        let v = import(&export(&s.items, md).unwrap(), md).unwrap();
        assert_eq!(v, s.items);
        assert!(!s.import_item(v[0].clone()))
    }
    let mut x = s.items[0].clone();
    x.id = 55;
    x.pinned = false;
    s.items.push(x);
    s.manage("立即精简");
    let _ = s.claim(now(), false, "本地规则".into());
    assert_eq!(s.items.len(), 1);
    assert!(s.items[0].pinned);
    s.cfg.ttl = 1;
    s.prune(now() + 864000);
    assert_eq!(s.items.len(), 1)
}

#[test]
fn default_settings_use_calm_daily_session_and_20_round_policy() {
    let c = Settings::default();
    assert!(!c.task);
    assert!(c.session);
    assert!(!c.hourly);
    assert_eq!(c.hours, 0);
    assert_eq!(c.interval, 0);
    assert_eq!(c.days, 1);
    assert_eq!(c.clock, "21:00");
    assert!(c.smart);
    assert_eq!((c.rounds, c.chars, c.tokens, c.idle), (20, 0, 0, 0));
    assert!(c.manual);
    assert_eq!(c.compact, 2);
    assert!(!c.monthly);
    assert!(c.cloud && c.share);
}
