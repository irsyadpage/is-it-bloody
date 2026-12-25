const fs = require("fs");
const path = require("path");

const ucdDir = process.argv[2] || process.env.BLOOD_UCD_DIR;
if (!ucdDir) {
  console.error("Usage: node gen_ucd.js <path-to-blood-pkg-regex-ucd>");
  console.error("   or set BLOOD_UCD_DIR=/path/to/blood/pkg/regex/ucd");
  process.exit(1);
}
const outPath = path.join(__dirname, "src", "ucd_tables.rs");

function read(name) {
  return fs.readFileSync(path.join(ucdDir, name), "utf8");
}

function extractConsts(src) {
  const out = {};
  const re = /priv const (UCD_[A-Z0-9_]+): str = "([^"]*)";/g;
  let m;
  while ((m = re.exec(src))) {
    out[m[1]] = m[2];
  }
  return out;
}

function extractScripts(src) {
  const rows = [];
  const re =
    /ScriptRow \{ long: "([^"]+)", code: "([^"]+)", table: (UCD_[A-Z0-9_]+), scx: (UCD_[A-Z0-9_]+) \}/g;
  let m;
  while ((m = re.exec(src))) {
    rows.push({ long: m[1], code: m[2], table: m[3], scx: m[4] });
  }
  return rows;
}

function extractAliases(src) {
  const rows = [];
  const re = /ScriptAlias \{ alias: "([^"]+)", table: (UCD_[A-Z0-9_]+) \}/g;
  let m;
  while ((m = re.exec(src))) {
    rows.push({ alias: m[1], table: m[2] });
  }
  return rows;
}

function extractAgeAliases(src) {
  const m = src.match(/priv const UCD_AGE_ALIASES: \[str; 54\] = \[([\s\S]*?)\];/);
  if (!m) throw new Error("age aliases missing");
  return [...m[1].matchAll(/"([^"]+)"/g)].map((x) => x[1]);
}

const ucd = read("ucd.blood");
const scripts = read("scripts.blood");
const props = read("unicode16_props.blood");
const consts = { ...extractConsts(ucd), ...extractConsts(scripts), ...extractConsts(props) };
const scriptRows = extractScripts(scripts);
const aliases = extractAliases(scripts);
const ageAliases = extractAgeAliases(scripts);

if (!consts.UCD_GC || !consts.UCD_WORD || !consts.UCD_AGE) {
  throw new Error("missing core UCD tables");
}
if (scriptRows.length < 170) {
  throw new Error("too few scripts: " + scriptRows.length);
}

function rustStr(s) {
  return JSON.stringify(s);
}

let out = "";
out += "//! Generated from Blood `pkg/regex/ucd` Unicode 16.0.0 tables.\n";
out += "//! Do not edit by hand; regenerate with `node gen_ucd.js <path-to-blood-ucd>`.\n\n";
out += "pub const UCD_GC: &str = " + rustStr(consts.UCD_GC) + ";\n";
out += "pub const UCD_WORD: &str = " + rustStr(consts.UCD_WORD) + ";\n";
out += "pub const UCD_DIGIT: &str = " + rustStr(consts.UCD_DIGIT) + ";\n";
out += "pub const UCD_SPACE: &str = " + rustStr(consts.UCD_SPACE) + ";\n";
out += "pub const UCD_FOLD: &str = " + rustStr(consts.UCD_FOLD) + ";\n";
out += "pub const UCD_AGE: &str = " + rustStr(consts.UCD_AGE) + ";\n";
out += "pub const UCD_PCRE_GRAPH: &str = " + rustStr(consts.UCD_PCRE_GRAPH) + ";\n";
out += "pub const UCD_PCRE_PRINT: &str = " + rustStr(consts.UCD_PCRE_PRINT) + ";\n\n";

out += "pub static TABLES: &[(&str, &str)] = &[\n";
for (const [name, value] of Object.entries(consts).sort()) {
  out += "    (" + rustStr(name) + ", " + rustStr(value) + "),\n";
}
out += "];\n\n";

out += "pub static SCRIPTS: &[(&str, &str, &str, &str)] = &[\n";
for (const row of scriptRows) {
  if (!consts[row.table] || !consts[row.scx]) {
    throw new Error("missing table for " + row.long);
  }
  out +=
    "    (" +
    rustStr(row.long) +
    ", " +
    rustStr(row.code) +
    ", " +
    rustStr(consts[row.table]) +
    ", " +
    rustStr(consts[row.scx]) +
    "),\n";
}
out += "];\n\n";

out += "pub static BINARY_ALIASES: &[(&str, &str)] = &[\n";
for (const row of aliases) {
  if (!consts[row.table]) throw new Error("missing alias table " + row.table);
  out += "    (" + rustStr(row.alias) + ", " + rustStr(consts[row.table]) + "),\n";
}
out += "];\n\n";

out += "pub static AGE_ALIASES: &[&str] = &[\n";
for (const a of ageAliases) {
  out += "    " + rustStr(a) + ",\n";
}
out += "];\n";

fs.writeFileSync(outPath, out);
console.log(
  "wrote",
  outPath,
  "consts",
  Object.keys(consts).length,
  "scripts",
  scriptRows.length,
  "aliases",
  aliases.length
);
