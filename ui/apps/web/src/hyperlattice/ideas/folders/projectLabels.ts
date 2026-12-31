export type ProjectDetails = {
  key: string;
  name: string;
  environmentLabel: string;
  workspaceRoot: string;
};

// Resolve collisions within the permitted scope, before search or pagination.
export function labelProjects<T extends ProjectDetails>(projects: readonly T[]) {
  const rows = projects.map((project) => ({
    project,
    name: project.name.trim().toLowerCase(),
    context: null as string | null,
  }));

  function refine(candidates: typeof rows, describe: (project: T) => string) {
    const seen = new Set<string>();
    const duplicates = new Set<string>();
    for (const { name, context } of candidates) {
      const label = name + "\n" + context;
      if (seen.has(label)) duplicates.add(label);
      seen.add(label);
    }
    const ambiguous = candidates.filter(({ name, context }) => duplicates.has(name + "\n" + context));
    for (const row of ambiguous) row.context = describe(row.project);
    return ambiguous;
  }

  const sameName = refine(rows, (project) => project.environmentLabel);
  const sameMachine = refine(sameName, ({ environmentLabel, workspaceRoot }) => {
    const path = workspaceRoot.replaceAll("\\", "/").replace(/\/+$/, "");
    return [path.split("/").slice(-2).join("/"), environmentLabel].filter(Boolean).join(" · ");
  });
  const sameSuffix = refine(sameMachine, ({ environmentLabel, workspaceRoot }) =>
    [workspaceRoot, environmentLabel].filter(Boolean).join(" · "),
  );
  refine(sameSuffix, (project) => project.key);

  return rows.map((row) => {
    const { project } = row;
    const { name, environmentLabel, workspaceRoot, key } = project;
    const context = row.context === null ? "" : row.context || workspaceRoot || key;
    const label = context
      ? [name, environmentLabel, workspaceRoot, context === key ? key : ""].filter(Boolean).join(" · ")
      : name;
    const search = [name, environmentLabel, workspaceRoot, context].join(" ").toLowerCase();
    return { ...project, context, label, search };
  });
}
