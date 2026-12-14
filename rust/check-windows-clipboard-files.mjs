import assert from "node:assert/strict";
import { spawn } from "node:child_process";
import { once } from "node:events";
import { mkdir, writeFile } from "node:fs/promises";
import path from "node:path";
import { createInterface } from "node:readline";
import { pathToFileURL } from "node:url";

const fixture = String.raw`
$ErrorActionPreference = 'Stop'
Add-Type -AssemblyName System.Windows.Forms
Add-Type -TypeDefinition @'
using System;
using System.Collections.Generic;
using System.ComponentModel;
using System.Runtime.InteropServices;
using System.Threading;

public static class ClipboardFixture {
    [DllImport("user32.dll", SetLastError=true)] static extern bool OpenClipboard(IntPtr window);
    [DllImport("user32.dll")] static extern bool CloseClipboard();
    [DllImport("user32.dll", SetLastError=true)] static extern bool EmptyClipboard();
    [DllImport("user32.dll")] static extern IntPtr GetClipboardOwner();
    [DllImport("user32.dll")] static extern uint GetClipboardSequenceNumber();
    [DllImport("user32.dll")] static extern uint EnumClipboardFormats(uint format);
    [DllImport("user32.dll", SetLastError=true)] static extern IntPtr GetClipboardData(uint format);
    [DllImport("user32.dll", SetLastError=true)] static extern IntPtr SetClipboardData(uint format, IntPtr data);
    [DllImport("user32.dll", CharSet=CharSet.Unicode)] static extern uint RegisterClipboardFormat(string name);
    [DllImport("ole32.dll")] static extern IntPtr OleDuplicateData(IntPtr data, uint format, uint flags);
    [DllImport("kernel32.dll")] static extern UIntPtr GlobalSize(IntPtr data);
    [DllImport("kernel32.dll")] static extern IntPtr GlobalAlloc(uint flags, UIntPtr bytes);
    [DllImport("kernel32.dll")] static extern IntPtr GlobalLock(IntPtr data);
    [DllImport("kernel32.dll")] static extern bool GlobalUnlock(IntPtr data);
    [DllImport("kernel32.dll")] static extern IntPtr GlobalFree(IntPtr data);

    static readonly Dictionary<uint, IntPtr> saved = new Dictionary<uint, IntPtr>();
    static uint sequence;
    static bool ownsFixture;

    static void Open(IntPtr window) {
        for (int attempt = 0; attempt < 25; ++attempt) {
            if (OpenClipboard(window)) return;
            Thread.Sleep(20);
        }
        throw new Win32Exception();
    }

    public static void Save(IntPtr window) {
        Open(window);
        try {
            for (uint format = EnumClipboardFormats(0); format != 0; format = EnumClipboardFormats(format)) {
                IntPtr existing = GetClipboardData(format);
                // The fixture only replaces a clipboard whose current memory formats it can restore.
                if (existing == IntPtr.Zero || GlobalSize(existing) == UIntPtr.Zero)
                    throw new InvalidOperationException("Cannot preserve the current clipboard format " + format);
                IntPtr copy = OleDuplicateData(existing, format, 0);
                if (copy == IntPtr.Zero) throw new InvalidOperationException("Could not copy clipboard format " + format);
                saved.Add(format, copy);
            }
            sequence = GetClipboardSequenceNumber();
        } finally { CloseClipboard(); }
    }

    public static void Set(IntPtr window, string name, byte[] bytes) {
        uint format = name == "NativeDrop" ? 15u : name == "UnicodeText" ? 13u : RegisterClipboardFormat(name);
        if (format == 0) throw new Win32Exception();
        IntPtr handle = GlobalAlloc(2, (UIntPtr)bytes.Length);
        if (handle == IntPtr.Zero) throw new OutOfMemoryException();
        try {
            IntPtr data = GlobalLock(handle);
            if (data == IntPtr.Zero) throw new Win32Exception();
            try { Marshal.Copy(bytes, 0, data, bytes.Length); }
            finally { GlobalUnlock(handle); }
            Open(window);
            try {
                if (ownsFixture ? GetClipboardOwner() != window : GetClipboardSequenceNumber() != sequence)
                    throw new InvalidOperationException("The clipboard changed during the test");
                if (!EmptyClipboard()) throw new Win32Exception();
                ownsFixture = true;
                if (SetClipboardData(format, handle) == IntPtr.Zero) throw new Win32Exception();
                handle = IntPtr.Zero;
            } finally { CloseClipboard(); }
        } finally { if (handle != IntPtr.Zero) GlobalFree(handle); }
    }

    public static void Restore(IntPtr window) {
        try {
            Open(window);
            try {
                // A subsequent copy from another program belongs to that program.
                if (!ownsFixture || GetClipboardOwner() != window) return;
                if (!EmptyClipboard()) throw new Win32Exception();
                foreach (uint format in new List<uint>(saved.Keys)) {
                    if (SetClipboardData(format, saved[format]) == IntPtr.Zero) throw new Win32Exception();
                    saved.Remove(format);
                }
            } finally { CloseClipboard(); }
        } finally {
            foreach (IntPtr handle in saved.Values) GlobalFree(handle);
            saved.Clear();
        }
    }
}
'@
$window = [System.Windows.Forms.Form]::new()
try {
    [ClipboardFixture]::Save($window.Handle)
    [Console]::WriteLine('ready')
    while ($line = [Console]::ReadLine()) {
        $parts = $line.Split('|')
        [ClipboardFixture]::Set($window.Handle, $parts[0], [Convert]::FromBase64String($parts[1]))
        [Console]::WriteLine('set')
    }
} finally {
    [ClipboardFixture]::Restore($window.Handle)
    $window.Dispose()
}
`;

export async function checkWindowsClipboardFiles(evaluate, directory) {
  const parent = path.join(directory, "文件夹");
  const file = path.join(parent, "已复制的文件.txt");
  await mkdir(parent);
  const content = "TernDock 剪贴板内容";
  await writeFile(file, content);
  // The expected descriptors come from the actual fixture, independently of
  // the decoder. Duplicates and a missing file must not reach the renderer.
  const expected = [
    { path: file, name: path.basename(file), size: Buffer.byteLength(content), isDirectory: false },
    { path: parent, name: path.basename(parent), size: 0, isDirectory: true },
  ];
  const paths = [file, parent, file, path.join(parent, "missing")].join("\0") + "\0\0";
  const wide = Buffer.from(paths, "utf16le");
  const dropHeader = Buffer.alloc(20);
  dropHeader.writeUInt32LE(20, 0);
  dropHeader.writeUInt32LE(1, 16);
  const drop = Buffer.concat([dropHeader, wide]);
  const uris = [file, parent, file, path.join(parent, "missing")].map(entry => pathToFileURL(entry).href);
  const uriList = "# ignored\r\n" + uris.join("\r\n") + "\r\n";
  const samples = [
    ["FileNameW", wide],
    ["FileName", Buffer.from(paths, "utf8")],
    ["NativeDrop", drop],
    ["FileDrop", drop],
    ["text/uri-list", Buffer.from(uriList)],
    ["UnicodeText", Buffer.from(uriList + "\0", "utf16le")],
    ["FileDrop", Buffer.alloc(12), []],
    ["UnicodeText", Buffer.from(file + "\0", "utf16le"), []],
    // More than a pipe buffer, including CRLF and a UTF-16 surrogate pair.
    ["UnicodeText", Buffer.from("TD 中文 📄\r\n".repeat(8192) + "\0", "utf16le"), []],
  ];
  const child = spawn("powershell.exe", [
    "-STA", "-NoProfile", "-NonInteractive", "-EncodedCommand", Buffer.from(fixture, "utf16le").toString("base64"),
  ], { windowsHide: true, stdio: ["pipe", "pipe", "inherit"] });
  child.stdin.on("error", () => {});
  const stopped = once(child, "close");
  const lines = createInterface({ input: child.stdout })[Symbol.asyncIterator]();
  async function expect(message) {
    assert.equal((await Promise.race([lines.next(), stopped.then(() => ({ done: true }))])).value, message);
  }
  try {
    await expect("ready");
    for (const [format, data, baseline = expected] of samples) {
      child.stdin.write(format + "|" + data.toString("base64") + "\n");
      await expect("set");
      assert.deepEqual(await evaluate("netcatty.readClipboardFiles()"), baseline, format);
      if (format === "UnicodeText") {
        const text = await evaluate("netcatty.readClipboardText()");
        assert.ok(text === data.toString("utf16le").slice(0, -1), "clipboard text was lost or truncated");
      }
    }
  } finally {
    child.stdin.end();
    assert.deepEqual(await stopped, [0, null]);
  }
  console.log("Installed WebView2 verified Windows file drops, legacy formats, file URIs, Unicode byte counts, duplicate removal and invalid clipboard data.");
}
