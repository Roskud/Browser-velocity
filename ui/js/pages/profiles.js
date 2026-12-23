// velocity://profiles
import { call } from "../lib/bridge.js";
import { h, icon, mount } from "../lib/dom.js";
import { t } from "../lib/i18n.js";
import { initPage, dialog, notice, showError, toast } from "../lib/page.js";
import { profileName, profileInitial, profileContrastColor } from "../lib/profile.js";

await initPage("page.profiles");

let data = { profiles: [], current: "", colors: [] };
const grid = h("div.profile-grid");

mount(
  document.getElementById("app"),
  h(
    "div.main",
    h(
      "div.content",
      h(
        "div.page-header",
        h("h1", { text: t("page.profiles") }),
        h("div.actions", h("button.btn.primary", { onclick: () => editProfile(null) }, icon("plus"), t("prof.new")))
      ),
      h("p.page-sub", { text: t("prof.intro") }),
      grid
    )
  )
);

function swatches(colors, chosen, onPick) {
  const buttons = colors.map((color) =>
    h("button.swatch", {
      class: color === chosen ? "active" : "",
      style: { background: color },
      attrs: { "aria-label": t("prof.color"), "aria-pressed": String(color === chosen) },
      onclick: (event) => {
        event.preventDefault();
        for (const [index, button] of buttons.entries()) {
          const active = colors[index] === color;
          button.classList.toggle("active", active);
          button.setAttribute("aria-pressed", String(active));
        }
        onPick(color);
      },
    })
  );
  return h("div.swatches", buttons);
}

function card(profile) {
  const isCurrent = profile.id === data.current;
  const name = profileName(profile);
  return h(
    "div.profile-card",
    { class: isCurrent ? "current" : "" },
    h("div.avatar", { style: { background: profile.color, color: profileContrastColor(profile.color) }, text: profileInitial(profile).toUpperCase() }),
    h(
      "div.grow",
      // A long name is cut short; the whole of it shows on hover.
      h("div.name", { text: name, title: name }),
      h("div.sub", {
        text: isCurrent ? t("prof.current") : profile.running ? t("prof.running") : t("prof.closed"),
      })
    ),
    h(
      "div.card-actions",
      isCurrent
        ? null
        : h("button.btn.small", {
            text: t("common.open"),
            onclick: async () => {
              try {
                await call("profiles.open", { id: profile.id });
                toast(t("prof.opening", { name }), "ok");
              } catch (error) {
                showError(error);
              }
            },
          }),
      h("button.icon-btn", { title: t("common.edit"), attrs: { "aria-label": t("common.edit") }, onclick: () => editProfile(profile) }, icon("edit")),
      isCurrent || profile.running
        ? null
        : h("button.icon-btn", { title: t("common.delete"), attrs: { "aria-label": t("common.delete") }, onclick: () => deleteProfile(profile) }, icon("trash"))
    )
  );
}

function render() {
  mount(grid, data.profiles.map(card));
}

async function load() {
  try {
    data = await call("profiles.list");
    render();
  } catch (error) {
    showError(error);
  }
}

async function editProfile(profile) {
  // A profile the user never named offers its default name to be changed;
  // left as it is, the profile keeps following the interface's language.
  const shown = profile ? profileName(profile) : "";
  const name = h("input.input", { type: "text", maxLength: 40, value: shown });
  const nameError = h("div.error.hidden", { text: t("prof.name_required") });
  name.addEventListener("input", () => {
    name.classList.remove("invalid");
    nameError.classList.add("hidden");
  });
  let color = profile ? profile.color : data.colors[0];
  const saved = await dialog({
    title: t(profile ? "prof.edit" : "prof.new"),
    iconName: "user",
    build: () =>
      h(
        "div.form",
        h("label.field", h("span.field-label", { text: t("common.name") }), name, nameError),
        h("div.field", h("span.field-label", { text: t("prof.color") }), swatches(data.colors, color, (picked) => (color = picked))),
        profile ? null : h("div.hint", { text: t("prof.new.hint") })
      ),
    buttons: [
      { label: t("common.cancel"), kind: "ghost", value: false },
      {
        label: t(profile ? "common.save" : "prof.create"),
        kind: "primary",
        onclick: async () => {
          // The host refuses an empty name too; saying so here is clearer.
          if (!name.value.trim()) {
            name.classList.add("invalid");
            nameError.classList.remove("hidden");
            name.focus();
            return false;
          }
          if (profile) {
            if (name.value.trim() !== shown) await call("profiles.rename", { id: profile.id, name: name.value });
            if (color !== profile.color) await call("profiles.set_color", { id: profile.id, color });
          } else {
            await call("profiles.create", { name: name.value, color });
          }
        },
      },
    ],
  });
  if (saved === true) await load();
}

async function deleteProfile(profile) {
  // Deleting a profile destroys its history, cookies, bookmarks and proxy
  // list. The name has to be typed to confirm, and the host checks it too.
  // The name typed is the one shown; the host is sent the name it keeps
  // (none for a profile never named).
  const shown = profileName(profile);
  const typed = h("input.input", { type: "text", autocomplete: "off", spellcheck: false });
  await dialog({
    title: t("prof.delete.title", { name: shown }),
    // The warning below carries the icon.
    iconName: null,
    build: () =>
      h(
        "div.form",
        notice("danger", t("prof.delete.text")),
        h("label.field", h("span.field-label", { text: t("prof.delete.type", { name: shown }) }), typed)
      ),
    buttons: [
      { label: t("common.cancel"), kind: "ghost", value: false },
      {
        label: t("prof.delete.confirm"),
        kind: "danger",
        onclick: async () => {
          if (typed.value !== shown) {
            typed.classList.add("invalid");
            return false;
          }
          await call("profiles.delete", { id: profile.id, confirm_name: profile.name });
          toast(t("prof.deleted", { name: shown }), "ok");
          return true;
        },
      },
    ],
  });
  await load();
}

await load();
