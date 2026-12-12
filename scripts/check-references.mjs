// Vite erases types without checking unresolved identifiers. Keep this check
// independent from the outstanding type errors in the full project.
import ts from "typescript";

const formatHost = {
  getCanonicalFileName: name => name,
  getCurrentDirectory: ts.sys.getCurrentDirectory,
  getNewLine: () => ts.sys.newLine,
};
const config = ts.getParsedCommandLineOfConfigFile("tsconfig.json", {}, {
  ...ts.sys,
  onUnRecoverableConfigFileDiagnostic(error) {
    throw new Error(ts.formatDiagnostic(error, formatHost));
  },
});
if (config.errors.length) throw new Error(ts.formatDiagnostics(config.errors, formatHost));

const isProduction = file => !/\.(test|spec)\.[cm]?tsx?$/.test(file);
const program = ts.createProgram(config.fileNames.filter(isProduction), config.options);
const references = new Set([
  2304, 2503, 2552, 18004, // undeclared names, namespaces and shorthand properties
  2305, 2307, 2613, 2614, 2724, // missing modules and exports
  1361, 2693, // type-only imports or types used as runtime values
]);
const errors = program.getSemanticDiagnostics().filter(diagnostic =>
  references.has(diagnostic.code) && (!diagnostic.file || isProduction(diagnostic.file.fileName))
);
if (errors.length) {
  console.error(ts.formatDiagnostics(errors, formatHost));
  process.exitCode = 1;
} else {
  console.log("Production TypeScript references resolved.");
}
