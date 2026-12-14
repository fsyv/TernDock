import fs from "node:fs/promises";
import path from "node:path";

// Windows without Developer Mode may deny file symlinks. A junction still
// exercises lstat, readlink, realpath and unlink against an actual reparse point.
export async function createTestLink(link: string, target: string, directory = false) {
  try {
    await fs.symlink(target, link, directory ? "dir" : "file");
    return { target, file: link };
  } catch (error) {
    if (process.platform !== "win32" || (error as NodeJS.ErrnoException).code !== "EPERM") throw error;
    const absolute = path.resolve(path.dirname(link), target);
    // Keep the junction outside its own target tree, even for links to siblings.
    const folder = directory ? absolute : path.join(path.dirname(absolute), "..", path.basename(path.dirname(absolute)) + "-target");
    if (!directory) {
      await fs.mkdir(folder, { recursive: true });
      const copy = path.join(folder, path.basename(absolute));
      try {
        await fs.link(absolute, copy);
      } catch (linkError) {
        if ((linkError as NodeJS.ErrnoException).code !== "EEXIST") throw linkError;
      }
    }
    await fs.symlink(folder, link, "junction");
    return { target: folder, file: directory ? link : path.join(link, path.basename(absolute)) };
  }
}
