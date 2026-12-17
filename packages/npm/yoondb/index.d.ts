export interface CompileResponse {
  markdown: string;
  estimated_tokens: number;
  included_ids: string[];
  pruned_superseded_count: number;
  graph_expanded_count: number;
  degraded_offline: boolean;
}

export function commit(dbPath: string, payload: Record<string, unknown>): { commit_id: number; branch: string };
export function query(dbPath: string, payload: Record<string, unknown>): Record<string, unknown>;
export function compile(dbPath: string, payload: Record<string, unknown>): CompileResponse;
export function capsule(dbPath: string, opts?: { branch?: string; from?: number; to?: number }): string;
