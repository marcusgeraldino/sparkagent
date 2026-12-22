/**
 * Mount the shared perspective renderer. Returns a complete observer/RAF cleanup.
 * `onFrame` runs on every drawn frame, so other motion can share the same clock.
 */
export function initNodal(root?: ParentNode, onFrame?: (now: number) => void): () => void;
