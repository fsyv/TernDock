import assert from "node:assert/strict";
import test from "node:test";
import React from "react";
import { Dropdown, DropdownContent, DropdownTrigger } from "./ui/dropdown";
import { Combobox } from "./ui/combobox";
import { AsidePanel } from "./ui/aside-panel";
import { createDomRenderer, dispatchDomEvent, installDomEnvironment } from "./test-support/renderReactDom";

test("candidate selection, closing a picker and closing its panel require separate keys", async () => {
  const dom = installDomEnvironment();
  const renderer = await createDomRenderer(dom.document);
  const raf = globalThis.requestAnimationFrame;
  const cancel = globalThis.cancelAnimationFrame;
  globalThis.requestAnimationFrame = cb => dom.window.setTimeout(() => cb(0), 0);
  globalThis.cancelAnimationFrame = id => dom.window.clearTimeout(id);
  let escapes = 0;
  let changes = 0;
  const previews: string[] = [];
  try {
    await renderer.render(
      <AsidePanel open onClose={() => {}} onEscape={() => { escapes++; }}>
        <Combobox value="work" options={[{ value: "work", label: "Work" }]}
          onInputValueChange={value => previews.push(value)}
          onValueChange={() => { changes++; }} />
      </AsidePanel>,
    );
    const input = renderer.container.querySelector("input")!;
    const press = (key: string, init: KeyboardEventInit = {}) => dispatchDomEvent(input,
      new dom.window.KeyboardEvent("keydown", { key, bubbles: true, cancelable: true, ...init }));
    await press("ArrowDown");
    assert.equal(input.getAttribute("aria-expanded"), "true");
    await press("Enter", { isComposing: true });
    await press("Escape", { keyCode: 229 });
    assert.equal(changes, 0);
    assert.equal(input.getAttribute("aria-expanded"), "true");
    await press("Escape");
    assert.equal(input.getAttribute("aria-expanded"), "false");
    assert.equal(previews.at(-1), "work");
    assert.equal(escapes, 0);
    await press("Escape");
    assert.equal(escapes, 1);
  } finally {
    await renderer.unmount();
    globalThis.requestAnimationFrame = raf;
    globalThis.cancelAnimationFrame = cancel;
    dom.cleanup();
  }
});

test("single-action menus dismiss their portal when the selected action hides its trigger", async () => {
  const dom = installDomEnvironment();
  const renderer = await createDomRenderer(dom.document);
  const sequence: string[] = [];
  function Toolbar() {
    const [editing, setEditing] = React.useState(false);
    return <>
      <div hidden={editing}>
        <Dropdown onOpenChange={open => { if (!open) sequence.push("dismiss"); }}>
          <DropdownTrigger asChild><button>New</button></DropdownTrigger>
          <DropdownContent closeOnSelect>
            <button disabled>Unavailable</button>
            <button onClick={() => { sequence.push("select"); setEditing(true); }}><span>VNC</span></button>
          </DropdownContent>
        </Dropdown>
      </div>
      {editing && <input autoFocus />}
    </>;
  }
  try {
    await renderer.render(<Toolbar />);
    const click = (el: Element) => dispatchDomEvent(el, new dom.window.MouseEvent("click", { bubbles: true }));
    await click(renderer.container.querySelector("button")!);
    const menu = dom.document.querySelector('[role="menu"]')!;
    assert.equal(dom.document.activeElement?.textContent, "VNC");
    await click(menu.querySelector("span")!);
    assert.deepEqual(sequence, ["select", "dismiss"]);
    assert.ok(!dom.document.querySelector('[role="menu"]'));
    assert.equal(dom.document.activeElement?.tagName, "INPUT");
  } finally {
    await renderer.unmount();
    dom.cleanup();
  }
});
