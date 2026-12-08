import { writeSync } from "node:fs";

function write(fd: number, level: string, msg: string, fields?: Record<string, unknown>): void {
  const line = JSON.stringify({
    time: new Date().toISOString(),
    level,
    msg,
    ...fields,
  });
  writeSync(fd, `${line}\n`);
}

/** Line-oriented logs that flush immediately, including when stdout is not a TTY. */
export const log = {
  info(msg: string, fields?: Record<string, unknown>): void {
    write(1, "info", msg, fields);
  },
  error(msg: string, fields?: Record<string, unknown>): void {
    write(2, "error", msg, fields);
  },
};
