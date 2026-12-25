use crate::*;
use rz_dom::parse_html;

fn runtime(html: &str) -> (Runtime, std::sync::mpsc::Receiver<Completion>, tokio::runtime::Runtime) {
    let tokio = tokio::runtime::Runtime::new().unwrap();
    let (tx, rx) = std::sync::mpsc::channel();
    let tx = std::sync::Mutex::new(tx);
    let host = Host::new(
        parse_html(html),
        Url::parse("https://page.test/dir/index.html?q=1#top").unwrap(),
        Fetcher::new(),
        tokio.handle().clone(),
        Arc::new(move |c| drop(tx.lock().unwrap().send(c))),
    );
    (Runtime::new(host).unwrap(), rx, tokio)
}

fn logs(r: &Runtime) -> Vec<String> {
    r.host.borrow().console.iter().map(|l| l.1.clone()).collect()
}

#[test]
fn dom_manipulation() {
    let (mut r, _rx, _t) = runtime("<div id=a><p class=x>one</p></div>");
    r.run_script(
        "const a = document.getElementById('a');
         const p = document.createElement('p');
         p.textContent = 'two'; p.className = 'x'; p.dataset.userName = 'n'; p.style.color = 'red';
         a.appendChild(p);
         a.insertAdjacentHTML('beforeend', '<i>three</i>');
         console.log(document.querySelectorAll('#a > .x').length, a.children.length, a.textContent);
         console.log(a.lastChild.tagName, p.getAttribute('data-user-name'), p.getAttribute('style'), p.parentNode === a);
         console.log(a.firstChild.outerHTML, location.pathname, location.search, new URL('../x?a=b', location.href).href);
         console.log(typeof __rz, new URLSearchParams('a=1&b=%20').get('b') === ' ');",
    );
    assert_eq!(
        logs(&r),
        [
            "2 3 onetwothree",
            "I n color: red true",
            "<p class=\"x\">one</p> /dir/index.html ?q=1 https://page.test/x?a=b",
            "undefined true",
        ]
    );
}

#[test]
fn events_bubble_and_can_cancel() {
    let (mut r, _rx, _t) = runtime("<div id=a><a id=b href=/x onclick=\"console.log('inline')\">l</a></div>");
    r.run_script(
        "document.getElementById('a').addEventListener('click', () => console.log('bubbled'));
         document.addEventListener('click', () => console.log('capture'), true);
         document.getElementById('b').addEventListener('click', e => e.preventDefault());",
    );
    let b = r.host.borrow().doc.element_by_id("b").unwrap();
    // The test page has no CSP, so inline handlers run.
    assert!(!r.dispatch(Some(b), "click", true, None));
    assert_eq!(logs(&r), ["capture", "inline", "bubbled"]);
}

#[test]
fn timers_promises_and_storage() {
    let (mut r, _rx, _t) = runtime("");
    r.run_script(
        "setTimeout(() => console.log('timer'), 0);
         const id = setTimeout(() => console.log('cancelled'), 0); clearTimeout(id);
         Promise.resolve().then(() => console.log('micro'));
         localStorage.setItem('k', 'v'); console.log(localStorage.getItem('k'), localStorage.length);",
    );
    std::thread::sleep(Duration::from_millis(5));
    assert_eq!(r.run_timers(), None);
    assert_eq!(logs(&r), ["v 1", "micro", "timer"]);
}

#[test]
fn fetch_round_trip_and_csp() {
    let (mut r, rx, _t) = runtime("");
    r.run_script("fetch('data:application/json,{\"a\":1}').then(x => x.json()).then(j => console.log(j.a))");
    r.complete(rx.recv_timeout(Duration::from_secs(5)).unwrap());
    assert_eq!(logs(&r), ["1"]);

    r.host.borrow_mut().console.clear();
    r.host.borrow_mut().policy.add("default-src 'none'; script-src 'self'");
    r.run_script("fetch('https://page.test/x').catch(e => console.log('refused')); try { eval('1') } catch (e) { console.log('no eval') }");
    r.complete(rx.recv_timeout(Duration::from_secs(5)).unwrap());
    assert!(logs(&r).contains(&"no eval".to_owned()));
    assert!(logs(&r).contains(&"refused".to_owned()));
}

#[test]
fn runaway_scripts_stop_and_canvas_draws() {
    let (mut r, _rx, _t) = runtime("<canvas id=c width=10 height=10></canvas>");
    r.run_script("while (true) {}");
    r.run_script("const c = document.getElementById('c').getContext('2d'); c.fillStyle = 'red'; c.fillRect(0, 0, 10, 10);");
    let id = r.host.borrow().doc.element_by_id("c").unwrap();
    let px = r.host.borrow().canvases[&id].pixmap.pixel(5, 5).unwrap();
    assert_eq!((px.red(), px.green(), px.alpha()), (255, 0, 255));
    assert!(logs(&r).iter().any(|l| l.contains("Uncaught")));
}
