use super::*;

enum Message {
    Task(String, String, String, u64, i64),
    Used(String, Vec<u64>, u64),
    End(mpsc::Sender<()>),
}
static SENDER: OnceLock<mpsc::Sender<Message>> = OnceLock::new();
pub fn running() -> bool {
    SENDER.get().is_some()
}
pub fn local(url: &str) -> bool {
    let Some(rest) = url
        .strip_prefix("http://")
        .or_else(|| url.strip_prefix("https://"))
    else {
        return false;
    };
    let host = rest.split('/').next().unwrap_or_default();
    ["127.0.0.1", "localhost", "[::1]"].iter().any(|h| {
        host == *h
            || host
                .strip_prefix(h)
                .and_then(|s| s.strip_prefix(':'))
                .is_some_and(|s| s.parse::<u16>().is_ok())
    })
}
pub fn context(q: &str, local: bool, channel: &str) -> String {
    scoped_context(q, local, channel, None)
}
pub fn scoped_context(q: &str, local: bool, channel: &str, project: Option<&str>) -> String {
    let Some(tx) = SENDER.get() else {
        return String::new();
    };
    read(|s| {
        if project.is_some_and(|p| p != s.cfg.project) {
            return String::new();
        }
        let (context, ids) = s.select(q, local);
        if !ids.is_empty() {
            let _ = tx.send(Message::Used(channel.into(), ids, s.generation));
        }
        context
    })
    .unwrap_or_default()
}
pub fn command(t: &str) -> Option<String> {
    if !running() || !reserved(t) {
        return None;
    }
    Some(update(|s| s.manage(t)).map_or_else(
        |_| "无法访问本地记忆。".into(),
        |v| v.unwrap_or_else(|| "请单独说出记忆管理命令。".into()),
    ))
}
pub fn reserved(t: &str) -> bool {
    let t = t.trim().trim_start_matches("请").trim_start_matches("帮我");
    [
        "记住",
        "忘掉",
        "你记得什么",
        "整理最近一周",
        "单独保存项目",
        "立即总结",
        "立即精简",
        "开启无痕会话",
        "进入无痕会话",
        "退出无痕会话",
        "暂停记忆",
        "恢复记忆",
    ]
    .iter()
    .any(|p| t.starts_with(p))
}
#[derive(Default)]
pub struct Request(Option<(String, String, u64)>);
impl Request {
    pub fn new(text: &str) -> Self {
        if !running() || !safe(text) {
            return Self::default();
        }
        Self(
            read(|s| {
                (s.cfg.active() && s.cfg.automatic && s.cfg.save != "仅明确要求")
                    .then(|| (text.into(), s.cfg.project.clone(), s.generation))
            })
            .ok()
            .flatten(),
        )
    }
    pub fn done(self, source: &str) {
        if let (Some((text, project, g)), Some(tx)) = (self.0, SENDER.get()) {
            let _ = tx.send(Message::Task(text, source.into(), project, g, now()));
        }
    }
}
pub fn start(
    busy: impl Fn() -> bool + Send + 'static,
    resolve: impl Fn(&Settings) -> (String, Vec<String>) + Send + 'static,
    infer: impl Fn(&mut Job) -> Option<String> + Send + Sync + 'static,
) {
    let (tx, rx) = mpsc::channel();
    if running()
        || update(|s| {
            if s.cfg.private {
                s.cfg.private = false;
                s.generation += 1
            }
            s.boundary();
        })
        .is_err()
        || SENDER.set(tx).is_err()
    {
        return;
    }
    let infer = std::sync::Arc::new(infer);
    std::thread::spawn(move || {
        let mut next = 0;
        let mut catalog = 0;
        let mut models = vec![];
        loop {
            let mut closing = None;
            match rx.recv_timeout(Duration::from_millis(500)) {
                Ok(Message::Task(text, source, project, g, at)) => {
                    while update(|s| {
                        if s.generation == g {
                            s.enqueue(text.clone(), source.clone(), project.clone(), at)
                        }
                    })
                    .is_err()
                    {
                        std::thread::sleep(Duration::from_millis(250))
                    }
                }
                Ok(Message::Used(channel, ids, g)) => {
                    let _ = update(|s| {
                        if s.generation == g && s.cfg.active() {
                            s.record(&channel, ids)
                        }
                    });
                }
                Ok(Message::End(ack)) => {
                    let _ = update(|s| s.boundary());
                    closing = Some(ack);
                    next = 0;
                }
                Err(_) => (),
            }
            let t = now();
            if t < next {
                continue;
            }
            next = t + 2;
            let Ok((cfg, pending)) = update(|s| {
                s.tick(t);
                (s.cfg.clone(), s.until > 0 || s.tidy)
            }) else {
                continue;
            };
            if let Some(ack) = closing {
                // Persist first. The caller waits at most three seconds before exiting.
                if pending {
                    if let Ok(_guard) =
                        crate::locks::held(&crate::places::data().join("personal.worker"), false)
                    {
                        let (model, _) = resolve(&cfg);
                        let occupied = busy();
                        if let Ok(Some(mut job)) = update(|s| {
                            if s.cfg == cfg {
                                s.lease = 0;
                                s.claim(t, occupied, model)
                            } else {
                                None
                            }
                        }) {
                            let reply = if job.model == "本地规则" {
                                None
                            } else {
                                infer(&mut job)
                            };
                            let _ = update(|s| s.finish(job, reply, now()));
                        }
                    }
                }
                let _ = ack.send(());
                break;
            }
            if !pending && catalog > t {
                continue;
            }
            let (name, options) = resolve(&cfg);
            if catalog <= t || models != options || pending {
                models = options;
                catalog = t + 30;
                let _ = update(|s| if s.cfg==cfg {s.models = models.clone();s.effective_model=name.clone();});
            }
            if !pending {
                continue;
            }
            // OS lifetime covers the entire call, including calls that outlive the lease.
            // A lock acquired after a crash proves no previous worker is still running.
            let Ok(guard) =
                crate::locks::held(&crate::places::data().join("personal.worker"), false)
            else {
                continue;
            };
            let occupied = busy();
            if let Ok(Some(mut job)) = update(|s| {
                if s.cfg == cfg {
                    s.lease = 0;
                    s.claim(t, occupied, name)
                } else {
                    None
                }
            }) {
                let run = infer.clone();
                std::thread::spawn(move || {
                    let _guard = guard;
                    let reply = if job.model == "本地规则" {
                        None
                    } else {
                        run(&mut job)
                    };
                    let _ = update(|s| s.finish(job, reply, now()));
                });
            }
        }
    });
}
pub fn close() {
    if let Some(tx) = SENDER.get() {
        let (ack, rx) = mpsc::channel();
        let _ = tx.send(Message::End(ack));
        let _ = rx.recv_timeout(Duration::from_secs(3));
    }
}
