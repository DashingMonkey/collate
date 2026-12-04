import type { HistoryCommit } from '../shared/types';
export interface GraphRow {
  lane: number;
  incoming: boolean;
  through: { from: number; to: number }[];
  parents: number[];
  width: number;
}
export function graphRows(commits: HistoryCommit[]): GraphRow[] {
  let lanes: string[] = [];
  return commits.map((commit) => {
    let lane = lanes.indexOf(commit.oid);
    const incoming = lane !== -1;
    if (lane === -1) {
      lane = lanes.length;
      lanes.push(commit.oid);
    }
    const before = [...lanes];
    const after = [...lanes];
    after.splice(lane, 1);
    commit.parents.forEach((parent, index) => {
      if (!after.includes(parent))
        after.splice(index === 0 ? Math.min(lane, after.length) : after.length, 0, parent);
    });
    const result = {
      lane,
      incoming,
      through: before.flatMap((oid, from) => (oid === commit.oid ? [] : [{ from, to: after.indexOf(oid) }])),
      parents: commit.parents.map((p) => after.indexOf(p)).filter((p) => p >= 0),
      width: Math.max(before.length, after.length, 1),
    };
    lanes = after;
    return result;
  });
}
