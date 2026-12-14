"use strict";

// Only the window identities needed by the reference bridge tests.
const mains = new Set();
let settings = null;

exports.getMainWindows = () => [...mains];
exports.getMainWindow = () => mains.values().next().value ?? null;
exports.getAppContentWindows = exports.getMainWindows;
exports.getSettingsWindow = () => settings;
exports.register = (main, preferences) => {
  mains.add(main);
  settings = preferences;
  return () => {
    mains.delete(main);
    if (settings === preferences) settings = null;
  };
};
