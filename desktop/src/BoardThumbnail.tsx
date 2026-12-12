import { useEffect, useRef, useState } from "react";
import { exportToCanvas } from "@excalidraw/excalidraw";
import { parseSceneJSON } from "@excalidraw/excalidraw/data/blob";
import { getNonDeletedElements } from "@excalidraw/element";
import { renderPaperGrid } from "@excalidraw/excalidraw/paperGrid";

import { repository } from "./repository";

import type { BoardFile } from "./repository";
import type { ThumbnailCache } from "./thumbnailCache";

// Serialize thumbnail work so a large gallery cannot decode many image-heavy
// boards at once. Only visible cards are queued and unmounted cards are skipped.
let thumbnailQueue: Promise<unknown> = Promise.resolve();

/** Export read-only scene data, never mount a second editor or persist normalization. */
export async function renderThumbnail(
  content: string,
  ownerDocument: Document,
) {
  const data = parseSceneJSON(content);
  const elements = getNonDeletedElements(data.elements || []);
  if (!elements.length) {
    const canvas = ownerDocument.createElement("canvas");
    canvas.width = 480;
    canvas.height = 280;
    const context = canvas.getContext("2d")!;
    const background = data.appState?.viewBackgroundColor || "#ffffff";
    context.fillStyle = background;
    context.fillRect(0, 0, canvas.width, canvas.height);
    renderPaperGrid(context, {
      style: data.appState?.paperGrid || "none",
      background,
      width: canvas.width,
      height: canvas.height,
    });
    return canvas.toDataURL("image/png");
  }
  const canvas = await exportToCanvas({
    elements,
    files: data.files || {},
    appState: {
      ...data.appState,
      exportBackground: true,
      exportWithDarkMode: false,
      exportEmbedScene: false,
    },
    maxWidthOrHeight: 480,
    exportPadding: 24,
  });
  return canvas.toDataURL("image/png");
}

export function BoardThumbnail({
  file,
  cache,
}: {
  file: BoardFile;
  cache: ThumbnailCache;
}) {
  const host = useRef<HTMLDivElement>(null);
  const [visible, setVisible] = useState(false);
  const [preview, setPreview] = useState<string | null>(null);
  const [failed, setFailed] = useState(false);
  useEffect(() => {
    const node = host.current!;
    const ownerWindow = node.ownerDocument.defaultView!;
    if (!ownerWindow.IntersectionObserver) {
      setVisible(true);
      return;
    }
    const observer = new ownerWindow.IntersectionObserver(
      (entries) => {
        if (entries.length) {
          setVisible(entries[entries.length - 1].isIntersecting);
        }
      },
      { rootMargin: "240px" },
    );
    observer.observe(node);
    return () => observer.disconnect();
  }, []);
  useEffect(() => {
    if (!visible) {
      setPreview(null);
      return;
    }
    let cancelled = false;
    const ownerDocument = host.current!.ownerDocument;
    setPreview(null);
    setFailed(false);
    const job = thumbnailQueue.then(async () => {
      if (cancelled) {
        return null;
      }
      // Verify the bytes even when an external writer preserved the mtime.
      // The native command returns the new content on a miss in the same read.
      const cached = cache.get(file.name);
      const board = cached
        ? await repository.readIfChanged(file.name, cached.revision)
        : await repository.read(file.name);
      if (cancelled) {
        return null;
      }
      if (!board) {
        return cached?.image ?? null;
      }
      cache.remove(file.name);
      const image = await renderThumbnail(board.content, ownerDocument);
      if (!cancelled) {
        cache.put(file.name, board.revision, image);
      }
      return image;
    });
    thumbnailQueue = job.catch(() => null);
    void job
      .then((image) => {
        if (!cancelled) {
          setPreview(image);
        }
      })
      .catch(() => {
        if (!cancelled) {
          setFailed(true);
        }
      });
    return () => {
      cancelled = true;
    };
  }, [visible, file, cache]);
  return (
    <div ref={host} className="board-thumbnail">
      {preview ? (
        <img
          src={preview}
          alt=""
          draggable={false}
          onError={() => {
            cache.remove(file.name);
            setPreview(null);
            setFailed(true);
          }}
        />
      ) : (
        <span className="thumbnail-placeholder" aria-hidden="true">
          {failed ? "预览不可用" : ""}
        </span>
      )}
    </div>
  );
}
