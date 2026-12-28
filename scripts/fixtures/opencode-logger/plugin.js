const lifecycle = new Set(["session.created", "session.idle", "session.compacted", "session.deleted"]);
const isObject = value => value !== null && typeof value === "object" && !Array.isArray(value);

// Offline callback collector for an isolated fixture harness, not an installer.
// The harness supplies a synchronous, in-memory sink for sanitized inputs.
// No fallback to a file, process cwd, host logger or ambient configuration.
export default async function FixtureLogger({ emit }) {
  if (typeof emit !== "function") throw new Error("fixture sink required");
  return {
    event: async (...args) => {
      if (args.length !== 1 || !isObject(args[0])) return;
      const { event } = args[0];
      if (!isObject(event) || !lifecycle.has(event.type) || !isObject(event.properties)) return;
      const props = event.properties;
      const { info } = props;
      if (info !== undefined && !isObject(info)) return;
      const sessionID = "sessionID" in props ? props.sessionID : info?.id;
      if (typeof sessionID !== "string" || !/^[a-zA-Z0-9][a-zA-Z0-9._+-]{0,95}$/.test(sessionID)) return;
      if (info?.id !== undefined && info.id !== sessionID) return;
      if (props.directory !== undefined && info?.directory !== undefined && props.directory !== info.directory) return;
      return emit({ callback: "event", args });
    },
    "tool.execute.after": async (...args) => emit({ callback: "tool.execute.after", args }),
  };
}
