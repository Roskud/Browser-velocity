// velocity://about
import { call } from "../lib/bridge.js";
import { h, icon, mount } from "../lib/dom.js";
import { t } from "../lib/i18n.js";
import { initPage, link, notice, section, showError } from "../lib/page.js";

await initPage("page.about");

const main = h("div.content");
mount(document.getElementById("app"), h("div.main", main));

function fact(label, value) {
  return h("div.row", h("div.text", h("div.label", { text: label })), h("div.control.selectable.mono", { text: value || "–" }));
}

try {
  const info = await call("app.info");
  mount(
    main,
    h(
      "div.about-hero",
      h("div.about-logo", icon("zap")),
      h("div", h("h1", { text: info.name }), h("div.muted", { text: t("about.version", { version: info.version, build: info.build, target: info.target }) }))
    ),
    info.restart_pending ? notice("warn", t("set.restart_pending")) : null,
    section(
      t("about.engine"),
      h(
        "div.group",
        fact(t("about.engine.name"), info.engine),
        fact(t("about.engine.version"), info.engine_version),
        fact(t("about.os"), info.os),
        fact(t("about.network"), info.network)
      ),
      h("p.section-note", { text: t("about.engine.note") })
    ),
    section(
      t("about.profile"),
      h(
        "div.group",
        fact(t("about.profile.name"), info.profile.name),
        fact(t("about.profile.dir"), info.profile_dir),
        fact(t("about.data_dir"), info.data_dir),
        fact(t("about.vault"), info.vault)
      ),
      info.vault_persistent ? null : notice("warn", t("pm.notice.vault_session"))
    ),
    section(
      t("about.pages"),
      h(
        "div.about-links",
        ["settings", "proxy", "privacy", "performance", "profiles", "history", "bookmarks", "downloads"].map((page) =>
          link(`velocity://${page}`, t(`page.${page}`), "btn")
        )
      )
    ),
    section(t("about.legal"), h("p.section-note", { text: t("about.legal.text") }))
  );
} catch (error) {
  showError(error);
}
