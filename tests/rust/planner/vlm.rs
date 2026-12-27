#[test]
fn only_calls_after_reasoning_are_executable() {
    let call = super::tool_call_text("computer_use", &[("action".into(), "scroll".into())].into_iter().collect());
    let (action, calls) = super::parse_calls(&format!("<think>{call}</think>Action: scroll\n{call}"));
    assert_eq!(action, "scroll");
    assert_eq!(calls.len(), 1);
    assert_eq!(calls[0]["action"], "scroll");
}

#[test]
fn delta_history_replays_the_same_overview_and_releases_it_when_folded() {
    use super::*;
    use kalino_base::frames::{png_url, shrunk};

    let mut settings = Settings::new("", "");
    settings.delta = 0.5;
    settings.delta_whole = 160;
    let planner = VLMPlanner::new(settings);
    let me = &planner.shared;
    let mut st = me.lock();
    let mut frame = Frame::new(640, 480, vec![255; 640 * 480 * 4]).unwrap();
    st.canvas = Some(frame.clone());
    st.turns.push(Turn { image: png_url(&frame).unwrap().into(), ..Turn::default() });
    st.base = 1;
    frame.pixels[0] = 0;
    let image: Url = png_url(&frame).unwrap().into();
    let (grey, pixels) = glance_and_pixels(&image);
    assert_eq!(grey, glance(&image).ok());
    let (parts, canvas) = me.parts(&st, pixels);
    assert_eq!(parts.as_ref().unwrap().len(), 1);
    let canvas = canvas.unwrap();
    assert_eq!(canvas.pixels, frame.pixels);
    let overview: Url = shrunk_frame(&image, &canvas, 160).unwrap().into();
    assert_eq!(&*overview, shrunk(&image, 160).unwrap());
    let words = [String::from("look"), String::new(), String::new()];
    let now = Heard::default();
    let first = me.messages(&mut st, &overview, &words, "", parts.as_ref(), &now);
    st.turns.push(Turn { image, overview: Some(overview), parts, ..Turn::default() });
    let next = me.messages(&mut st, &Url::default(), &words, "", Some(&vec![]), &now);
    assert_eq!(first, next[..first.len()]);
    st.turns.push(Turn::default());
    st.folded = 2;
    me.release(&mut st);
    assert!(st.turns[1].overview.is_none());
    assert!(st.uids.is_empty());
}
