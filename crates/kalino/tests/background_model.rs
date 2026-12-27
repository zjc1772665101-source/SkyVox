use kalino::{menu::Providers, providers};
use kalino_models::chatgpt::PLAN_SCOPE;
use serde_json::json;
use std::{
    fs,
    sync::{Arc, Mutex},
};

#[test]
fn independent_selection_survives_restart_and_does_not_switch_main() {
    let root = std::env::temp_dir().join(format!(
        "skyvox-model-{}-{:?}",
        std::process::id(),
        std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).unwrap().as_nanos()
    ));
    fs::create_dir_all(&root).unwrap();
    let store = root.join("providers.json");
    let login = root.join("chatgpt.json");
    fs::write(
        &store,
        json!({"use":"chatgpt","chatgpt":{"model":"primary","reasoning":"low","speed":"priority"}}).to_string(),
    )
    .unwrap();
    fs::write(&login, json!({"access_token":"mock","scopes":[PLAN_SCOPE]}).to_string()).unwrap();
    let choice = Arc::new(Mutex::new((None, String::new())));
    let effort = Arc::new(Mutex::new(None));
    let make = || {
        let selected = choice.clone();
        let tuning = effort.clone();
        let cfg = providers::saved("chatgpt", &store).unwrap();
        Providers::new(
            Box::new(|kind, cfg| {
                assert_eq!(kind, "chatgpt");
                Ok(providers::value(cfg, "model"))
            }),
            Box::new(|_, _| panic!("switched foreground")),
            Box::new(|_, _| None),
            ("chatgpt", &cfg),
            &store,
            &login,
            Box::new(|_| {}),
        )
        .unwrap()
        .background(move |p, name| *selected.lock().unwrap() = (p, name.into()))
        .background_reasoning(move |r| *tuning.lock().unwrap() = r.map(str::to_owned))
    };
    let mut menu = make();
    assert_eq!(menu.status().unwrap()["background_reasoning"], "follow");
    let set = |level:&str| json!({"kind":"background_reasoning","reasoning":level});
    menu.handle(&set("xhigh")).unwrap();
    assert!(menu.handle(&set("invalid")).is_err());
    assert_eq!(effort.lock().unwrap().as_deref(),Some("xhigh"));
    assert!(choice.lock().unwrap().0.is_none());
    menu.choices.insert("chatgpt".into(), json!(["primary", "secondary"]));
    menu.handle(&json!({"kind":"background_model","provider":"chatgpt","model":"secondary"})).unwrap();
    assert_eq!(choice.lock().unwrap().0.as_deref(), Some("secondary"));
    assert_eq!(providers::saved("chatgpt", &store).unwrap()["model"], "primary");
    assert!(menu.handle(&json!({"kind":"background_model","provider":"chatgpt","model":"unlisted"})).is_err());
    drop(menu);
    *effort.lock().unwrap() = None;
    *choice.lock().unwrap() = Default::default();
    let mut again = make();
    assert_eq!(effort.lock().unwrap().as_deref(),Some("xhigh"));
    assert_eq!(again.status().unwrap()["reasoning"],"low");
    assert_eq!(choice.lock().unwrap().0.as_deref(), Some("secondary"));
    assert_eq!(again.status().unwrap()["background_model"]["model"], "secondary");
    again.handle(&json!({"kind":"background_model","provider":"","model":""})).unwrap();
    assert_eq!(*choice.lock().unwrap(), (None, String::new()));
    assert_eq!(again.status().unwrap()["background_reasoning"],"xhigh");
    for level in ["off","minimal","low","medium","high","xhigh","max","follow"] {
        again.handle(&set(level)).unwrap();
        assert_eq!(again.status().unwrap()["background_reasoning"],level);
        assert_eq!(make().status().unwrap()["background_reasoning"], level);
    }
    assert_eq!(*effort.lock().unwrap(),None);
    let raw = providers::settings(&store).unwrap();
    assert!(!raw.contains_key("_background_reasoning"));
    assert!(!raw.contains_key("_background_model"));
    assert_eq!(raw["chatgpt"], json!({"model":"primary","reasoning":"low","speed":"priority"}));
}
