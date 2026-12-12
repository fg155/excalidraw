import type { BoardFile } from "./repository";

type Preview = { revision: string; image: string };

// One cache per open directory. Only store encoded PNGs and their native
// revisions, never parsed scenes, DOM nodes, or decoded image objects.
export class ThumbnailCache {
  private entries = new Map<string, Preview>();
  private bytes = 0;

  constructor(private readonly budget = 8 * 1024 * 1024) {}

  get(name: string) {
    const hit = this.entries.get(name);
    if (hit) {
      this.entries.delete(name);
      this.entries.set(name, hit);
    }
    return hit;
  }

  remove(name: string) {
    const old = this.entries.get(name);
    if (old) {
      this.bytes -= old.image.length * 2;
      this.entries.delete(name);
    }
  }

  put(name: string, revision: string, image: string) {
    this.remove(name);
    const bytes = image.length * 2;
    if (!image || bytes > this.budget) {
      return;
    }
    for (const key of this.entries.keys()) {
      if (this.bytes + bytes <= this.budget && this.entries.size < 128) {
        break;
      }
      this.remove(key);
    }
    this.entries.set(name, { revision, image });
    this.bytes += bytes;
  }

  retain(files: BoardFile[]) {
    if (!this.entries.size) {
      return;
    }
    const live = new Set(files.map((file) => file.name));
    for (const key of this.entries.keys()) {
      if (!live.has(key)) {
        this.remove(key);
      }
    }
  }
}
