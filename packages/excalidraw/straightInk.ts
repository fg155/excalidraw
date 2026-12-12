import { newLinearElement, getFreedrawStrokeWidth } from "@excalidraw/element";
import { pointFrom } from "@excalidraw/math";

import type { LocalPoint } from "@excalidraw/math";
import type {
  ExcalidrawFreeDrawElement,
  ExcalidrawElement,
  ExcalidrawLineElement,
  ExcalidrawLinearElement,
  NonDeleted,
} from "@excalidraw/element/types";

import type App from "./components/App";

/** Distance weighting avoids a pause's repeated pressure samples dominating a line. */
export const getStraightInkWidth = (element: ExcalidrawFreeDrawElement) => {
  let total = 0;
  let length = 0;
  for (let i = 1; i < element.points.length; i++) {
    const distance = Math.hypot(
      element.points[i][0] - element.points[i - 1][0],
      element.points[i][1] - element.points[i - 1][1],
    );
    total +=
      (distance *
        (getFreedrawStrokeWidth(element, element.pressures[i - 1]) +
          getFreedrawStrokeWidth(element, element.pressures[i]))) /
      2;
    length += distance;
  }
  return length
    ? total / length
    : getFreedrawStrokeWidth(element, element.pressures[0]);
};

/** Screen-space tolerances keep the gesture consistent at different zooms. */
export const isNearlyStraight = (
  points: readonly (readonly [number, number])[],
  zoom: number,
) => {
  if (points.length < 2) {
    return false;
  }
  const [sx, sy] = points[0];
  const [ex, ey] = points[points.length - 1];
  const dx = ex - sx;
  const dy = ey - sy;
  const length = Math.hypot(dx, dy);
  if (length * zoom < 24) {
    return false;
  }
  let travelled = 0;
  for (let i = 1; i < points.length; i++) {
    const [x, y] = points[i];
    travelled += Math.hypot(x - points[i - 1][0], y - points[i - 1][1]);
    const deviation = Math.abs(dx * (sy - y) - (sx - x) * dy) / length;
    if (deviation > Math.max(4 / zoom, length * 0.06)) {
      return false;
    }
  }
  return travelled / length <= 1.2;
};

export class StraightInk {
  private gesture: {
    id: string;
    straight: boolean;
    anchor: LocalPoint | null;
    timer: number | null;
    pointerId: number;
    pointerType: string;
    source: ExcalidrawFreeDrawElement;
    trackPressure: boolean;
    widthTotal: number;
    distance: number;
    lastPoint: LocalPoint;
    width: number | null;
  } | null = null;

  constructor(private app: App) {}

  start(
    element: ExcalidrawFreeDrawElement,
    event: Pick<PointerEvent, "shiftKey" | "pointerId" | "pointerType">,
  ) {
    this.clear();
    const config = this.app.props.straightInk;
    if (config?.shift || config?.hold) {
      this.gesture = {
        id: element.id,
        straight: !!(event.shiftKey && config.shift),
        anchor: null,
        timer: null,
        pointerId: event.pointerId,
        pointerType: event.pointerType,
        source: element,
        trackPressure: !!(event.shiftKey && config.shift),
        widthTotal: 0,
        distance: 0,
        lastPoint: pointFrom<LocalPoint>(0, 0),
        width: null,
      };
    }
  }

  clear() {
    if (this.gesture?.timer != null) {
      this.app.ownerWindow.clearTimeout(this.gesture.timer);
    }
    this.gesture = null;
  }

  isOtherPointer(event: Pick<PointerEvent, "pointerId">) {
    return !!this.gesture && event.pointerId !== this.gesture.pointerId;
  }

  ignorePalm(event: Pick<PointerEvent, "pointerType" | "pointerId">) {
    return (
      this.gesture?.pointerType === "pen" &&
      this.app.state.penMode &&
      event.pointerType === "touch" &&
      this.isOtherPointer(event)
    );
  }

  cancel = (event?: Pick<PointerEvent, "pointerId">) => {
    if (event && this.isOtherPointer(event)) {
      return;
    }
    const id = this.gesture?.id;
    this.clear();
    if (id && this.app.state.newElement?.id === id) {
      this.app.scene.replaceAllElements(
        this.app.scene
          .getElementsIncludingDeleted()
          .filter((el) => el.id !== id),
      );
      this.app.setState({ newElement: null, cursorButton: "up" });
    }
  };

  /** Returns true when the normal freehand point append should be skipped. */
  move(
    element: NonDeleted<ExcalidrawElement>,
    point: LocalPoint,
    pressure = 0.5,
  ) {
    const gesture = this.gesture;
    if (
      !gesture ||
      gesture.id !== element.id ||
      (element.type !== "freedraw" && element.type !== "line")
    ) {
      return false;
    }
    if (gesture.straight) {
      if (gesture.trackPressure) {
        const distance = Math.hypot(
          point[0] - gesture.lastPoint[0],
          point[1] - gesture.lastPoint[1],
        );
        gesture.widthTotal +=
          distance * getFreedrawStrokeWidth(gesture.source, pressure);
        gesture.distance += distance;
        gesture.lastPoint = point;
        gesture.width = gesture.distance
          ? gesture.widthTotal / gesture.distance
          : getFreedrawStrokeWidth(gesture.source, pressure);
      }
      this.preview(element, point);
      return true;
    }
    if (element.type !== "freedraw" || !this.app.props.straightInk?.hold) {
      return false;
    }
    const zoom = this.app.state.zoom.value;
    if (
      gesture.anchor &&
      Math.hypot(point[0] - gesture.anchor[0], point[1] - gesture.anchor[1]) *
        zoom <=
        3
    ) {
      return false;
    }
    if (gesture.timer != null) {
      this.app.ownerWindow.clearTimeout(gesture.timer);
      gesture.timer = null;
    }
    gesture.anchor = point;
    // Test the whole path only when the pen has actually paused.
    if (
      Math.hypot(
        point[0] - element.points[0][0],
        point[1] - element.points[0][1],
      ) *
        zoom >=
      24
    ) {
      gesture.timer = this.app.ownerWindow.setTimeout(() => {
        const current = this.app.state.newElement;
        if (
          this.gesture === gesture &&
          this.app.state.activeTool.type === "freedraw" &&
          this.app.props.straightInk?.hold &&
          current?.id === gesture.id &&
          current.type === "freedraw" &&
          isNearlyStraight(current.points, this.app.state.zoom.value)
        ) {
          gesture.straight = true;
          this.preview(current, current.points[current.points.length - 1]);
        }
      }, Math.max(200, Math.min(2000, this.app.props.straightInk.holdMs || 500)));
    }
    return false;
  }

  private preview(
    element: NonDeleted<ExcalidrawFreeDrawElement | ExcalidrawLinearElement>,
    point: LocalPoint,
  ) {
    // Use a real line throughout the preview, not a two-point freedraw outline.
    // Freedraw streamline smoothing pulls a sparse preview short of the pen tip.
    if (element.type === "line") {
      // A standalone stroke on top is painted by NewElementCanvas. Keep its
      // version and onChange updates without invalidating the static scene.
      // Stats also follows the scene nonce to measure the live bounds.
      const overlayOnly =
        !element.frameId &&
        !element.boundElements?.length &&
        !element.groupIds.length &&
        !this.app.state.stats.open &&
        this.app.scene.getNonDeletedElements().at(-1) === element;
      this.app.scene.mutateElement(
        element,
        {
          points: [pointFrom<LocalPoint>(0, 0), point],
          strokeWidth: this.gesture?.width ?? element.strokeWidth,
        },
        { informMutation: !overlayOnly, isDragging: false },
      );
      this.app.setState({ newElement: element });
    } else {
      const line = this.toLine(element, point);
      this.app.scene.replaceAllElements(
        this.app.scene
          .getElementsIncludingDeleted()
          .map((item) => (item.id === element.id ? line : item)),
      );
      this.app.setState({ newElement: line });
    }
  }

  finish(
    element: ExcalidrawFreeDrawElement | ExcalidrawLinearElement,
    point: LocalPoint,
  ) {
    const straight = this.gesture?.id === element.id && this.gesture.straight;
    this.clear();
    if (!straight) {
      return null;
    }
    return this.toLine(element, point);
  }

  private toLine(
    element: ExcalidrawFreeDrawElement | ExcalidrawLinearElement,
    point: LocalPoint,
  ): NonDeleted<ExcalidrawLineElement> {
    const line = newLinearElement({
      ...element,
      type: "line",
      points: [pointFrom<LocalPoint>(0, 0), point],
      width: Math.abs(point[0]),
      height: Math.abs(point[1]),
      roundness: null,
      // Only converted strokes use the clean style; ordinary pen preferences stay intact.
      roughness: 0,
      strokeWidth:
        element.type === "freedraw"
          ? this.gesture?.width ?? getStraightInkWidth(element)
          : element.strokeWidth,
      polygon: false,
    });
    return {
      ...line,
      type: "line",
      polygon: false,
      id: element.id,
      index: element.index,
      version: element.version + 1,
    };
  }
}
