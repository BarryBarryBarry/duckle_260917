// Preloaded into every agent Node process (through NODE_OPTIONS, so subagents
// get it too): names the process "Otter ETL Agent" in Activity Monitor, ps and
// top, and ignores Pi's own `process.title = "pi"` that would follow.
const TITLE = "Otter ETL Agent";
process.title = TITLE;
Object.defineProperty(process, "title", {
	configurable: true,
	enumerable: true,
	get: () => TITLE,
	set: () => {},
});
