export const ADMIN_PILL_ACCENTS = {
	live: "var(--poodle-color-status-success)",
	draft: "var(--underlay-color-danger, var(--poodle-color-status-danger))",
	free: "var(--poodle-color-status-success)",
	restricted: "var(--poodle-color-status-warning)",
	success: "var(--poodle-color-status-success)",
	warning: "var(--poodle-color-status-warning)",
	danger: "var(--underlay-color-danger, var(--poodle-color-status-danger))",
	info: "var(--poodle-color-status-info)",
	neutral: "var(--underlay-color-text-muted, var(--poodle-color-text-secondary))",
} as const;

export type AdminPillKind = keyof typeof ADMIN_PILL_ACCENTS;
