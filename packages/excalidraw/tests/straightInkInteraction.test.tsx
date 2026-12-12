import { Excalidraw } from "../index";

import { act, fireEvent, render } from "./test-utils";
import { Keyboard, Pointer, UI } from "./helpers/ui";

import type { PointerDownState } from "../types";

const { h } = window;
const mouse = new Pointer("mouse");

describe("straight ink pointer gestures", () => {
  beforeEach(async () => {
    await render(
      <Excalidraw
        handleKeyboardGlobally
        straightInk={{ version: 1, shift: true, hold: true, holdMs: 500 }}
      />,
    );
    UI.clickTool("freedraw");
  });

  it("keeps the origin fixed, uses arbitrary angles and stays in pen mode", () => {
    Keyboard.withModifierKeys({ shift: true }, () => mouse.downAt(20, 30));
    mouse.moveTo(100, 70);
    mouse.moveTo(140, 53);
    mouse.upAt();
    const line = h.elements[0];
    expect(line.type).toBe("line");
    expect([line.x, line.y]).toEqual([20, 30]);
    expect("points" in line && line.points).toEqual([
      [0, 0],
      [120, 23],
    ]);
    expect(h.state.activeTool.type).toBe("freedraw");
    Keyboard.undo();
    expect(h.elements.filter((el) => !el.isDeleted)).toHaveLength(0);
    Keyboard.redo();
    expect(h.elements.filter((el) => !el.isDeleted)[0].type).toBe("line");
  });

  it("does not start Shift mode in the middle of a stroke", () => {
    mouse.downAt(20, 30);
    Keyboard.withModifierKeys({ shift: true }, () => mouse.upAt(100, 70));
    expect(h.elements[0].type).toBe("freedraw");
  });

  it.each(["freedraw", "eraser"] as const)(
    "keeps a private %s pointer-down snapshot for observers who read it later",
    (tool) => {
      mouse.downAt(20, 30);
      mouse.upAt(80, 40);
      const first = h.elements[0];
      const originalX = first.x;
      const committed = h.store.snapshot.elements.get(first.id);
      if (tool === "eraser") {
        UI.clickTool(tool);
      }
      let state!: PointerDownState;
      const unsubscribe = h.app.onPointerDownEmitter.on((_, downState) => {
        state = downState;
      });
      mouse.downAt(30, 60);
      unsubscribe();
      act(() => h.app.scene.mutateElement(first, { x: originalX + 100 }));
      mouse.upAt(110, 80);

      const snapshot = state.originalElements;
      expect(state.originalElements).toBe(snapshot);
      expect([...snapshot.keys()]).toEqual([first.id]);
      const saved = snapshot.get(first.id)!;
      expect(saved.x).toBe(originalX);
      expect(saved).not.toBe(committed);
      if (
        saved.type !== "freedraw" ||
        first.type !== "freedraw" ||
        committed?.type !== "freedraw"
      ) {
        throw new Error("Expected freehand strokes");
      }
      expect(saved.points).not.toBe(first.points);
      expect(saved.points).not.toBe(committed.points);
      expect(saved.points[0]).not.toBe(committed.points[0]);
      expect(saved.points).toEqual(first.points);
      snapshot.clear();
      expect(h.store.snapshot.elements.has(first.id)).toBe(true);
    },
  );

  it("finishes ordinary handwriting without rebuilding the scene list", () => {
    mouse.downAt(20, 30);
    mouse.moveTo(80, 55);
    const list = h.app.scene.getNonDeletedElements();
    mouse.upAt(120, 60);
    expect(h.app.scene.getNonDeletedElements()).toBe(list);
    const stroke = list[0];
    expect(stroke.type === "freedraw" && stroke.points.at(-1)).toEqual([
      100, 30,
    ]);
    Keyboard.undo();
    expect(h.app.scene.getNonDeletedElements()).toHaveLength(0);
    Keyboard.redo();
    expect(h.app.scene.getNonDeletedElements()[0]).toEqual(
      expect.objectContaining({ id: stroke.id, type: "freedraw" }),
    );
  });

  it("converts after holding and moves only the endpoint", async () => {
    mouse.downAt(20, 30);
    mouse.moveTo(70, 32);
    mouse.moveTo(120, 30);
    await act(async () => {
      await new Promise((resolve) => setTimeout(resolve, 550));
    });
    mouse.moveTo(160, 100);
    mouse.upAt();
    const line = h.elements[0];
    expect(line.type).toBe("line");
    expect([line.x, line.y]).toEqual([20, 30]);
    expect("points" in line && line.points).toEqual([
      [0, 0],
      [140, 70],
    ]);
  });

  it.each(["escape", "blur", "pointercancel"])("cancels on %s", (kind) => {
    Keyboard.withModifierKeys({ shift: true }, () => mouse.downAt(20, 30));
    mouse.moveTo(100, 70);
    if (kind === "escape") {
      Keyboard.keyPress("Escape");
    } else if (kind === "blur") {
      fireEvent.blur(window);
    } else {
      fireEvent.pointerCancel(window, { pointerId: 1 });
    }
    mouse.upAt();
    expect(h.elements.filter((el) => !el.isDeleted)).toHaveLength(0);
  });
});
