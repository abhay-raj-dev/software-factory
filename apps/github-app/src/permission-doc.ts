import { SetupError } from "./setup-error.js";

export interface DocumentedGrant {
  permissions: Record<string, "read" | "write">;
  events: Record<string, true>;
  refused: string[];
}

/** Pull the permission, event, and refused blocks out of a markdown document. */
export function parsePermissionDoc(markdown: string): DocumentedGrant {
  return {
    permissions: parsePermissionTable(extractBlock(markdown, "permissions")),
    events: parseEventTable(extractBlock(markdown, "events")),
    refused: parseRefusedList(extractBlock(markdown, "refused")),
  };
}

export function extractBlock(markdown: string, name: string): string {
  const begin = `<!-- ${name}:begin -->`;
  const end = `<!-- ${name}:end -->`;
  const start = markdown.indexOf(begin);
  const finish = markdown.indexOf(end);
  if (start < 0 || finish < 0 || finish < start) {
    throw new SetupError(`missing ${name} block`);
  }
  if (markdown.indexOf(begin, start + begin.length) !== -1) {
    throw new SetupError(`duplicate ${name} block`);
  }
  return markdown.slice(start + begin.length, finish);
}

function parsePermissionTable(block: string): Record<string, "read" | "write"> {
  const permissions: Record<string, "read" | "write"> = {};
  for (const line of tableRows(block)) {
    const cells = splitRow(line);
    if (cells.length < 2) {
      throw new SetupError("permission row is missing cells");
    }
    const name = codeCell(cells[0] ?? "");
    const access = codeCell(cells[1] ?? "");
    if (!/^[a-z_]+$/.test(name)) {
      throw new SetupError(`invalid permission name ${name}`);
    }
    if (access !== "read" && access !== "write") {
      throw new SetupError(`${name} access must be read or write`);
    }
    if (Object.hasOwn(permissions, name)) {
      throw new SetupError(`duplicate permission ${name}`);
    }
    permissions[name] = access;
  }
  if (Object.keys(permissions).length === 0) {
    throw new SetupError("permission table is empty");
  }
  return permissions;
}

function parseEventTable(block: string): Record<string, true> {
  const events: Record<string, true> = {};
  for (const line of tableRows(block)) {
    const cells = splitRow(line);
    const name = codeCell(cells[0] ?? "");
    if (!/^[a-z_]+$/.test(name)) {
      throw new SetupError(`invalid event name ${name}`);
    }
    if (Object.hasOwn(events, name)) {
      throw new SetupError(`duplicate event ${name}`);
    }
    events[name] = true;
  }
  if (Object.keys(events).length === 0) {
    throw new SetupError("event table is empty");
  }
  return events;
}

function parseRefusedList(block: string): string[] {
  const refused: string[] = [];
  for (const raw of block.split(/\r?\n/)) {
    const line = raw.trim();
    if (line === "") {
      continue;
    }
    if (!line.startsWith("- ")) {
      throw new SetupError(`expected a refused-permission item, got ${line}`);
    }
    const name = line.slice(2).trim();
    if (!/^[a-z_]+$/.test(name)) {
      throw new SetupError(`invalid refused permission ${name}`);
    }
    if (refused.includes(name)) {
      throw new SetupError(`duplicate refused permission ${name}`);
    }
    refused.push(name);
  }
  if (refused.length === 0) {
    throw new SetupError("refused permission list is empty");
  }
  return refused;
}

function tableRows(block: string): string[] {
  const rows: string[] = [];
  for (const raw of block.split(/\r?\n/)) {
    const line = raw.trim();
    if (line === "") {
      continue;
    }
    if (!line.startsWith("|")) {
      throw new SetupError(`expected a table row, got ${line}`);
    }
    const cells = splitRow(line);
    const first = cells[0] ?? "";
    if (first === "Permission" || first === "Event" || isSeparator(first)) {
      continue;
    }
    rows.push(line);
  }
  return rows;
}

function splitRow(line: string): string[] {
  if (!line.startsWith("|") || !line.endsWith("|")) {
    throw new SetupError("table row must start and end with |");
  }
  return line
    .slice(1, -1)
    .split("|")
    .map((cell) => cell.trim());
}

function codeCell(cell: string): string {
  if (!cell.startsWith("`") || !cell.endsWith("`") || cell.length < 3) {
    throw new SetupError(`expected a code cell, got ${cell}`);
  }
  const inner = cell.slice(1, -1);
  if (inner.includes("`")) {
    throw new SetupError("code cell contains a backtick");
  }
  return inner;
}

function isSeparator(cell: string): boolean {
  return /^:?-+:?$/.test(cell);
}
