//! Pictures of the Work view, the page of a Markdown file and the tab of cards, with made-up data: no hub is asked and
//! no file is read.

use mot::Theme;
use serde_json::{Value, json};

use super::{WINDOW, made};
use crate::frame::App;

#[cfg(test)]
mod tests;

/// Draw the scene NAME: `work-{tree|board|task|empty}[-narrow]`, `markdown-{side|page|long|pictures}` or `cards-{tab|none}`.
pub(super) fn draw(
    b: &saman::Blocking,
    app: &mut App,
    theme: &Theme,
    name: &str,
) -> villa::Result<()> {
    let scene = name.split('-').nth(1).unwrap_or_default();
    match name.split('-').next() {
        Some("work") => work(b, app, theme, scene),
        Some("markdown") => markdown(b, app, theme, scene),
        _ => cards(b, app, theme, scene),
    }
}

/// One row of the outline, as the hub writes it.
fn row(id: &str, parent: Option<&str>, title: &str, state: &str, extra: Value) -> Value {
    let mut row = json!({
        "id": id, "kind": "task", "title": title, "state": state, "can_claim": state == "open",
        "parts": 0, "ver": 1, "below": {"done": 0, "all": 0, "aside": 0}, "from_file": false
    });
    if let Some(parent) = parent {
        row["parent"] = json!(parent);
    }
    for (key, value) in extra.as_object().into_iter().flatten() {
        row[key] = value.clone();
    }
    row
}

/// A project of several levels: every state, a long title, a type, a holder and a file's task.
fn tasks() -> Vec<Value> {
    let agent = json!({"holder": {"kind": "agent", "id": "agent:s1", "name": "builder"}});
    let below = |done: u64, all: u64| json!({"below": {"done": done, "all": all, "aside": 0}, "parts": all});
    vec![
        row("task:1", None, "Release the gateway", "open", below(1, 4)),
        row(
            "task:2",
            Some("task:1"),
            "Requests are answered one time",
            "claimed",
            json!({"parts": 2, "below": {"done": 0, "all": 2, "aside": 0}, "type": "epic"}),
        ),
        row(
            "task:3",
            Some("task:2"),
            "Keep each request until its reply is sent",
            "running",
            agent,
        ),
        row(
            "task:4",
            Some("task:2"),
            "A retry of the same request gets the same reply, also after the gateway starts again, \
             and the store holds no request longer than an hour",
            "needs-input",
            json!({"priority": 1, "labels": ["store"]}),
        ),
        row(
            "task:5",
            Some("task:1"),
            "Write the guide",
            "in-review",
            json!({}),
        ),
        row(
            "task:6",
            Some("task:1"),
            "Measure the reply time",
            "open",
            json!({}),
        ),
        row(
            "task:7",
            Some("task:1"),
            "Choose the port",
            "done",
            json!({"can_claim": false}),
        ),
        row(
            "task:8",
            None,
            "Publish the package",
            "open",
            json!({"can_claim": false, "waits_for": ["task:1"]}),
        ),
        row(
            "task:9",
            None,
            "Plan from a file",
            "open",
            json!({"from_file": true}),
        ),
    ]
}

/// What `graph/entity` says of the task that the `task` scene reads.
fn entity() -> Value {
    json!({
        "entity": {
            "body": "The gateway keeps the reply of a request by the request's key. A second request with the same key gets the \
                     reply that was kept.",
            "data": {"acceptance": "A test sends one request two times and reads one reply."}
        },
        "links": [{"kind": "blocks", "src": "task:4", "dst": "task:5"}],
        "notes": [{"body": "The store is one table. Its key is the hash of the request."}]
    })
}

fn work(b: &saman::Blocking, app: &mut App, theme: &Theme, scene: &str) -> villa::Result<()> {
    app.open_work_tab(WINDOW)?;
    app.scene_frame(b, WINDOW, theme)?;
    let rows = if scene == "empty" {
        Vec::new()
    } else {
        tasks()
    };
    let read = (scene == "task").then(entity);
    app.scene_work(rows, "task:4", read, scene == "board")?;
    app.scene_frame(b, WINDOW, theme)?;
    Ok(())
}

/// A page with every kind of block, long lines, and the things a page must only write and never load or run.
const PAGE: &str = "# Aurora\n\nA *small* gateway with **one** reply for each request. The reply is kept by the key of the request, so that a \
retry gets the same reply and nothing is done two times; see [the store](docs/store.md) and https://example.org/aurora.\n\n\
## Start\n\n- [x] copy `aurora.toml`\n- [ ] start the gateway\n\n1. Read the guide.\n2. Run it.\n\n\
| Setting | Default | What it does |\n|---|---|---|\n| `port` | 8080 | The port that the gateway listens on. |\n\
| `keep` | 1 h | How long a reply is kept for a retry of the same request. |\n\n\
```sh\naurora serve --port 8080 --store /var/lib/aurora --keep 1h --log-format json --log-level info --workers 4\n```\n\n\
> A note: the gateway writes no request to its log.\n\n![The flow of a request](https://example.org/flow.png)\n\n\
<script>alert(1)</script>\n\n[A file of the machine](file:///etc/hosts)\n\n---\n";

fn markdown(b: &saman::Blocking, app: &mut App, theme: &Theme, scene: &str) -> villa::Result<()> {
    let long = format!(
        "# Notes\n\n{}\n",
        "A line with many words and no break in it. ".repeat(30)
    );
    let text = match scene {
        "long" => &long,
        "pictures" => PICTURES,
        _ => PAGE,
    };
    if scene == "pictures" {
        let files = [
            ("docs/flow.png".to_owned(), made_png(2_400, 480)?),
            ("docs/mark.png".to_owned(), made_png(96, 64)?),
        ];
        app.made_pictures(files.into());
    }
    made::open(app, "docs/guide.md", text, smidja::How::Pin)?;
    app.scene_frame(b, WINDOW, theme)?;
    if scene == "page" || scene == "pictures" {
        app.as_page(WINDOW)?;
    } else {
        app.page_beside(WINDOW)?;
    }
    app.scene_frame(b, WINDOW, theme)?;
    app.sync_readings();
    app.scene_frame(b, WINDOW, theme)?;
    // a picture is read after the frame that drew its row, and drawn by the next one
    app.sync_readings();
    app.scene_frame(b, WINDOW, theme)?;
    Ok(())
}

/// A page with a picture that is wider than the page, a small one, one that is not there and one of the web.
const PICTURES: &str = "# Aurora\n\nThe flow of one request, in a picture that is wider than the page.\n\n![The flow of a request](docs/flow.png)\n\n\
The mark of the project is small:\n\n![The mark](docs/mark.png)\n\nThis one was moved away:\n\n![The old flow](docs/old-flow.png)\n\n\
This one is on the web:\n\n![A badge](https://example.org/badge.png)\n\nThe text goes on below the pictures.\n";

/// A made PNG file of WIDE by HIGH pixels: a checked field with a colour that goes from left to right, so that a picture
/// that is cut or stretched shows it.
fn made_png(wide: u32, high: u32) -> villa::Result<Vec<u8>> {
    let mut data = Vec::with_capacity((wide * high * 3) as usize);
    for y in 0..high {
        for x in 0..wide {
            let across = (x * 200 / wide) as u8;
            let square = if (x / 32 + y / 32) % 2 == 0 { 40 } else { 0 };
            data.extend([40 + across, 90 + square, 220 - across]);
        }
    }
    let failed = |_| villa::Error::internal("The scene's picture was not made.");
    let mut out = Vec::new();
    let mut encoder = png::Encoder::new(&mut out, wide, high);
    encoder.set_color(png::ColorType::Rgb);
    encoder.set_depth(png::BitDepth::Eight);
    let mut writer = encoder.write_header().map_err(failed)?;
    writer.write_image_data(&data).map_err(failed)?;
    drop(writer);
    Ok(out)
}

fn cards(b: &saman::Blocking, app: &mut App, theme: &Theme, scene: &str) -> villa::Result<()> {
    app.open_cards(WINDOW)?;
    app.scene_frame(b, WINDOW, theme)?;
    let rows = if scene == "none" {
        json!([])
    } else {
        let data = |v: Value| v.to_string();
        let task = |title: &str| data(json!({ "title": title }));
        json!([
            [
                3,
                "matrix",
                "builder wants to push the branch task/reply-store to origin",
                "",
                "task:3",
                data(json!({"command": "git push origin task/reply-store"})),
                1_767_000_000,
                task("Keep each request until its reply is sent")
            ],
            [
                2,
                "close",
                "builder says that the guide is written",
                "",
                "task:5",
                data(json!({"evidence": "docs/guide.md, 3 new sections"})),
                1_767_000_000,
                task("Write the guide")
            ],
            [
                1,
                "job",
                "A runner job wants to run a program",
                "job:7",
                "",
                data(json!({
                    "command": "cargo build --release --features aurora/store,aurora/metrics --target x86_64-unknown-linux-gnu"
                })),
                1_767_000_000,
                null
            ],
        ])
    };
    app.scene_cards(&json!({ "rows": rows }));
    app.scene_frame(b, WINDOW, theme)?;
    Ok(())
}
