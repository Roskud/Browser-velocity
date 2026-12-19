// The check the browser runs in a background tab before it puts the tab to
// sleep or unloads it (src/tabs/unsaved_input.js): does the page hold text
// the user typed and has not sent? Run here, in Chromium, as the engine of
// WebView2 runs it. Text is typed with real key presses, as a user would.
const { test, expect } = require("@playwright/test");
const fs = require("fs");
const path = require("path");

const probe = fs.readFileSync(path.join(__dirname, "..", "..", "src", "tabs", "unsaved_input.js"), "utf8");

/** What the check answers for the page as it is now. */
function check(page) {
  return page.evaluate(probe);
}

test("an empty page and an untouched form hold nothing", async ({ page }) => {
  await page.setContent("<p>Nothing to type into.</p>");
  expect(await check(page)).toBe(false);
  await page.setContent(
    `<form><input name="a"><input name="b" value="filled in by the site"><textarea>The site's own text</textarea>
     <input type="checkbox" checked><select><option>one</option><option selected>two</option></select></form>`
  );
  expect(await check(page)).toBe(false);
});

test("text typed into a field and left there is held", async ({ page }) => {
  await page.setContent(`<form><input id="name"><button type="button" id="other">Other</button></form>`);
  await page.locator("#name").pressSequentially("Ada Lovelace");
  // Still typing: the field has the focus.
  expect(await check(page)).toBe(true);
  // The user moved on to another part of the page.
  await page.locator("#other").click();
  expect(await check(page)).toBe(true);
});

test("a comment typed into a text area is held, also after the page took the text as its own", async ({ page }) => {
  // A page framework that keeps the field's original value in step with
  // what is typed (as React does): the value no longer differs from it.
  await page.setContent(`<textarea id="comment"></textarea><button id="other">Other</button>
    <script>
      const field = document.getElementById("comment");
      field.addEventListener("input", () => { field.defaultValue = field.value; });
    </script>`);
  await page.locator("#comment").pressSequentially("A long reply that took a while to write.");
  await page.locator("#other").click();
  expect(await page.evaluate(() => document.getElementById("comment").defaultValue)).toBe(
    "A long reply that took a while to write."
  );
  expect(await check(page)).toBe(true);
});

test("what a script put into a field is not the user's input", async ({ page }) => {
  await page.setContent(`<form><input id="city"><textarea id="bio"></textarea></form>
    <script>
      document.getElementById("city").value = "Lisbon";
      document.getElementById("bio").value = "Loaded from the server";
    </script>`);
  expect(await check(page)).toBe(false);
});

test("a field that was emptied again, or sent and cleared, holds nothing", async ({ page }) => {
  await page.setContent(`<input id="q"><button id="send">Send</button>
    <script>
      document.getElementById("send").addEventListener("click", () => {
        document.getElementById("q").value = "";
      });
    </script>`);
  await page.locator("#q").pressSequentially("hello");
  await page.locator("#send").click();
  expect(await check(page)).toBe(false);

  await page.setContent(`<input id="q"><button id="other">Other</button>`);
  await page.locator("#q").pressSequentially("abc");
  for (let i = 0; i < 3; i += 1) await page.keyboard.press("Backspace");
  await page.locator("#other").click();
  expect(await check(page)).toBe(false);
});

test("a password or a search typed is not worth keeping a page for", async ({ page }) => {
  await page.setContent(`<input type="password" id="pw"><input type="search" id="s"><button id="other">x</button>`);
  await page.locator("#pw").pressSequentially("hunter2");
  await page.locator("#s").pressSequentially("weather");
  await page.locator("#other").click();
  expect(await check(page)).toBe(false);
});

test("a focused field without text, or one that cannot be edited, holds nothing", async ({ page }) => {
  await page.setContent(`<input id="empty" autofocus><input id="ro" readonly value="x"><input id="off" disabled value="y">`);
  await page.locator("#empty").focus();
  expect(await check(page)).toBe(false);
  await page.locator("#ro").focus();
  expect(await check(page)).toBe(false);
});

test("an editor being typed into is held; an editable area nobody is in is not", async ({ page }) => {
  await page.setContent(`<div id="editor" contenteditable="true"></div><button id="other">x</button>
    <div id="article" contenteditable="true">The site's own text</div>`);
  await page.locator("#editor").click();
  await page.keyboard.type("Dear team,");
  expect(await check(page)).toBe(true);
  await page.locator("#other").click();
  expect(await check(page)).toBe(false);
});

test("a selected attachment survives blur and stops protecting the tab when cleared", async ({ page }) => {
  await page.setContent('<input type="file" hidden><button>Other</button>');
  const field = page.locator("input");
  expect(await check(page)).toBe(false);
  await field.setInputFiles({ name: "пустой.txt", mimeType: "text/plain", buffer: Buffer.alloc(0) });
  await page.locator("button").click();
  expect(await check(page)).toBe(true);
  await field.setInputFiles([]);
  expect(await check(page)).toBe(false);
});

test("a selected attachment in an embedded form protects its tab", async ({ page }) => {
  await page.setContent(`<iframe srcdoc='<input type="file" multiple>'></iframe>`);
  const field = page.frameLocator("iframe").locator("input");
  await field.setInputFiles({ name: "draft.txt", mimeType: "text/plain", buffer: Buffer.from("draft") });
  expect(await check(page)).toBe(true);
  await field.setInputFiles([]);
  expect(await check(page)).toBe(false);
});

test("a page that would ask before it is left is held", async ({ page }) => {
  await page.setContent(`<p>Draft</p><script>window.onbeforeunload = () => "unsaved";</script>`);
  expect(await check(page)).toBe(true);
});

test("fields of a frame of the same site count, inside shadow trees too", async ({ page }) => {
  await page.setContent(`<iframe id="frame" srcdoc="<textarea id='t'></textarea><button id='b'>x</button>"></iframe>`);
  const frame = page.frameLocator("#frame");
  await frame.locator("#t").pressSequentially("typed in a frame");
  await frame.locator("#b").click();
  expect(await check(page)).toBe(true);

  await page.setContent(`<comment-box id="box"></comment-box>
    <script>
      customElements.define("comment-box", class extends HTMLElement {
        constructor() {
          super();
          this.attachShadow({ mode: "open" }).innerHTML = "<textarea></textarea>";
        }
      });
    </script>`);
  await page.locator("#box textarea").pressSequentially("typed in a component");
  expect(await check(page)).toBe(true);
  await page.locator("#box textarea").blur();
  expect(await check(page)).toBe(true);
  await page.locator("#box textarea").fill("");
  expect(await check(page)).toBe(false);
});

test("a hidden file picker in nested open shadow roots protects the tab", async ({ page }) => {
  await page.setContent("<div id='outer'></div>");
  await page.evaluate(() => {
    const root = document.querySelector("#outer").attachShadow({ mode: "open" });
    const child = root.appendChild(document.createElement("section"));
    child.attachShadow({ mode: "open" }).innerHTML = "<input type=file hidden>";
  });
  const field = page.locator("input");
  expect(await check(page)).toBe(false);
  await field.setInputFiles({ name: "draft.txt", mimeType: "text/plain", buffer: Buffer.from("draft") });
  expect(await check(page)).toBe(true);
  await field.setInputFiles([]);
  expect(await check(page)).toBe(false);
});

test("a draft deep inside nested same-origin frames protects the tab", async ({ page }) => {
  await page.evaluate(() => {
    let doc = document;
    for (let i = 0; i < 5; i++) {
      const child = doc.createElement("iframe");
      doc.body.append(child);
      doc = child.contentDocument;
    }
    doc.body.innerHTML = "<textarea></textarea><button>Other</button>";
  });
  let frame = page;
  for (let i = 0; i < 5; i++) frame = frame.frameLocator("iframe");
  expect(await check(page)).toBe(false);
  await frame.locator("textarea").pressSequentially("draft");
  await frame.locator("button").click();
  expect(await check(page)).toBe(true);
});

test("a child frame can request confirmation before leaving", async ({ page }) => {
  await page.setContent("<iframe></iframe>");
  await page.evaluate(() => { frames[0].onbeforeunload = () => "draft"; });
  expect(await check(page)).toBe(true);
  await page.evaluate(() => { frames[0].onbeforeunload = null; });
  expect(await check(page)).toBe(false);
});

test("a frame of another site cannot be read, and is not an error", async ({ page }) => {
  await page.setContent(`<iframe src="data:text/html,<textarea>other site</textarea>"></iframe><p>page</p>`);
  expect(await check(page)).toBe(false);
});

test("the answer is a plain true or false, whatever the page did to itself", async ({ page }) => {
  // A page that broke the methods the check relies on gets the cautious
  // answer, never an exception.
  await page.setContent(`<input id="a"><script>Document.prototype.querySelectorAll = () => { throw new Error("no"); };</script>`);
  expect(await check(page)).toBe(true);
});

test("changed choices protect a draft until reset, including an implicit first option", async ({ page }) => {
  for (const markup of [
    '<input type="checkbox" checked>',
    '<input type="radio" name="size" checked><input type="radio" name="size">',
    '<select><option>First</option><option>Second</option></select>',
    '<select multiple><option selected>First</option><option>Second</option></select>',
  ]) {
    await page.setContent('<form>' + markup + '<button type="reset">Reset</button></form>');
    expect(await check(page), markup).toBe(false);
    if (markup.includes("select")) {
      await page.locator("select").focus();
      await page.keyboard.press("End");
      await page.keyboard.press("Enter");
    } else await page.locator("input").last().click();
    await page.locator("button").focus();
    expect(await check(page), markup).toBe(true);
    await page.locator("button").click();
    expect(await check(page), markup).toBe(false);
  }
});

test("clearing a prefilled field is an edit even after leaving the field", async ({ page }) => {
  await page.setContent('<textarea>Saved address</textarea><button>Other</button>');
  await page.locator("textarea").focus();
  await page.keyboard.press("ControlOrMeta+a");
  await page.keyboard.press("Backspace");
  await page.locator("button").focus();
  expect(await check(page)).toBe(true);
});

test("site preferences applied by script do not look like a changed form", async ({ page }) => {
  await page.setContent('<input type="checkbox"><select><option>First</option><option>Second</option></select>');
  await page.evaluate(() => {
    document.querySelector("input").checked = true;
    document.querySelector("select").selectedIndex = 1;
  });
  expect(await check(page)).toBe(false);
});

test("chat drafts in rich textboxes survive blur until the site clears them", async ({ page }) => {
  for (const attrs of ['role="textbox" contenteditable', 'contenteditable="plaintext-only"']) {
    await page.setContent(`<div id="chat" ${attrs}></div><button>Emoji</button>`);
    const chat = page.locator("#chat");
    await chat.pressSequentially("Unsent reply");
    await page.locator("button").click();
    expect(await check(page), attrs).toBe(true);
    await chat.evaluate(el => el.replaceChildren(document.createElement("br")));
    expect(await check(page)).toBe(false);
  }
});

test("nested editors count in open shadow trees but read-only article text does not", async ({ page }) => {
  await page.setContent('<section></section><button>Other</button>');
  await page.evaluate(() => {
    document.querySelector("section").attachShadow({ mode: "open" }).innerHTML =
      '<div role="textbox" contenteditable="false">Published</div><div role="textbox" contenteditable aria-readonly="true">Archive</div><div id="write" role="textbox" contenteditable></div>';
  });
  expect(await check(page)).toBe(false);
  await page.locator("#write").pressSequentially("draft");
  await page.locator("button").click();
  expect(await check(page)).toBe(true);
});
