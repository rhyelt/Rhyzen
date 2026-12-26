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

#[test]
fn select_elements_and_sync_interfaces() {
    let (mut r, _rx, _t) = runtime("<p>");
    r.run_script(
        "const s = document.createElement('select');
         for (const v of ['a','b']) { const o = document.createElement('option'); o.value = v; o.text = v.toUpperCase(); s.add(o); }
         s.selectedIndex = 1;
         console.log(s.options.length, s.value, s.selectedOptions[0].text, document.querySelectorAll('p') instanceof NodeList, new DOMException('x','AbortError').code);",
    );
    assert_eq!(logs(&r), ["2 b B true 20"]);
}

#[test]
fn xhr_reads_headers_sync_and_async() {
    let (mut r, rx, _t) = runtime("");
    r.run_script(
        "const a = new XMLHttpRequest();
         a.open('GET', 'data:text/plain,hi');
         a.onload = () => console.log('async', a.responseText, a.getAllResponseHeaders().includes('content-type: text/plain'));
         a.send();",
    );
    r.complete(rx.recv_timeout(Duration::from_secs(5)).unwrap());
    assert_eq!(logs(&r), ["async hi true"]);
}

#[test]
fn xhr_synchronous() {
    let (mut r, _rx, t) = runtime("");
    // The page thread is outside the async runtime, as in the browser.
    let _ = &t;
    r.run_script(
        "const s = new XMLHttpRequest(); s.open('GET', 'data:text/plain,now', false); s.send();
         console.log(s.status, s.responseText, s.getResponseHeader('Content-Type'));",
    );
    assert_eq!(logs(&r), ["200 now text/plain"]);
}

#[test]
fn injected_markup_scripts_never_run() {
    let (mut r, _rx, _t) = runtime("<body><div id=a></div></body>");
    r.run_script(
        "const a = document.getElementById('a');
         a.innerHTML = '<script>x()</script>';
         a.insertAdjacentHTML('beforeend', '<script>y()</script>');
         const s = document.createElement('script'); s.nonce = 'n1'; s.src = '/z.js'; a.append(s);
         console.log(s.getAttribute('nonce'));",
    );
    let host = r.host.borrow();
    assert_eq!(host.inserted.len(), 1);
    assert_eq!(host.console.last().unwrap().1, "n1");
}

#[test]
fn template_contents_can_be_cloned() {
    let (mut r, _rx, _t) = runtime("<body><template id=t><p><!--m-->hi</p></template></body>");
    r.run_script(
        "const t = document.getElementById('t');
         const copy = document.importNode(t.content, true);
         const u = document.createElement('template'); u.innerHTML = '<li>a</li>';
         console.log(copy.querySelector('p').textContent, t.cloneNode(true).content.childNodes.length, u.content.firstChild.localName, u.childNodes.length);",
    );
    assert_eq!(logs(&r), ["hi 1 li 0"]);
}

#[test]
fn response_bodies_stream() {
    let (mut r, _rx, _t) = runtime("");
    r.run_script(
        "(async () => {
           const parts = [];
           for await (const s of new Response('h\\u00e9llo').body.pipeThrough(new TextDecoderStream())) parts.push(s);
           const split = new ReadableStream({ start(c) { const b = new TextEncoder().encode('\\u20ac'); c.enqueue(b.slice(0, 1)); c.enqueue(b.slice(1)); c.close(); } });
           const reader = split.pipeThrough(new TextDecoderStream()).getReader();
           const first = await reader.read(), end = await reader.read();
           console.log(parts.join(''), first.value, end.done);
         })().catch((e) => console.log(e.message));",
    );
    assert_eq!(logs(&r), ["h\u{e9}llo \u{20ac} true"]);
}

/// Deliver what arrives until `done`, running timers as a browser would.
fn pump(r: &mut Runtime, rx: &std::sync::mpsc::Receiver<Completion>, done: impl Fn(&[String]) -> bool) -> Vec<String> {
    let deadline = std::time::Instant::now() + Duration::from_secs(10);
    while !done(&logs(r)) && std::time::Instant::now() < deadline {
        r.run_timers();
        if let Ok(c) = rx.recv_timeout(Duration::from_millis(10)) {
            r.complete(c);
        }
    }
    logs(r)
}

#[test]
fn workers_exchange_messages_without_sharing_objects() {
    let (mut r, rx, _t) = runtime("");
    r.run_script(
        "const code = `onmessage = (e) => { e.data.list.push(3); postMessage({ got: e.data, dom: typeof document + typeof window });
           e.ports[0].postMessage('via port'); close(); };`;
         const w = new Worker(URL.createObjectURL(new Blob([code])));
         const mine = { list: [1, 2], when: new Date(0), set: new Set(['a']), none: undefined };
         mine.self = mine;
         const channel = new MessageChannel();
         channel.port1.onmessage = (e) => console.log(e.data);
         w.onmessage = (e) => console.log(e.data.got.list.join(), mine.list.length, e.data.got.self === e.data.got, e.data.got.when.getTime(), e.data.got.set.has('a'), e.data.dom);
         w.postMessage(mine, [channel.port2]);",
    );
    let mut logged = pump(&mut r, &rx, |l| l.len() >= 2);
    logged.sort();
    assert_eq!(logged, ["1,2,3 2 true 0 true undefinedundefined", "via port"]);
}

#[test]
fn messages_respect_the_target_origin() {
    let (mut r, rx, _t) = runtime("");
    r.run_script(
        "onmessage = (e) => console.log(e.data, e.origin, e.source === window);
         postMessage('lost', 'https://elsewhere.test');
         postMessage('kept', 'https://page.test');",
    );
    assert_eq!(pump(&mut r, &rx, |l| !l.is_empty()), ["kept https://page.test true"]);
}

#[test]
fn empty_frames_have_a_fresh_window() {
    let (mut r, rx, _t) = runtime("<body></body>");
    r.run_script(
        "const f = document.createElement('iframe'); document.body.appendChild(f);
         const w = f.contentWindow;
         const original = JSON.stringify;
         JSON.stringify = () => 'patched';
         const clean = w.JSON.stringify([1]);
         JSON.stringify = original;
         const d = f.contentDocument, p = d.createElement('p');
         d.body.appendChild(p);
         console.log(clean, w.Object !== Object, typeof w.Object.getOwnPropertyNames,
           w === f.contentWindow, w.parent === window, d !== document, document.querySelectorAll('p').length);
         const s = document.createElement('iframe'); s.setAttribute('sandbox', 'allow-scripts'); document.body.appendChild(s);
         console.log(s.contentDocument, typeof s.contentWindow.JSON);
         const x = document.createElement('iframe'); x.src = 'https://other.test/'; document.body.appendChild(x);
         console.log(x.contentDocument, typeof x.contentWindow.Object);",
    );
    assert_eq!(
        pump(&mut r, &rx, |l| l.len() == 3),
        ["[1] true function true true true 0", "null undefined", "null undefined"]
    );
}
