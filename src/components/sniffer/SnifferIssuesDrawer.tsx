import type { SnifferIssuePage } from "../../types";

interface SnifferIssuesDrawerProps {
  issues: SnifferIssuePage;
  issuePageIndex: number;
  onPrevPage: () => void;
  onNextPage: () => void;
}

export function SnifferIssuesDrawer({
  issues,
  issuePageIndex,
  onPrevPage,
  onNextPage,
}: SnifferIssuesDrawerProps) {
  return (
    <section className="sniffer-issues" aria-label="Scan issues">
      <h3>Scan issues</h3>
      {issues.rows.map((issue) => (
        <article key={issue.id}>
          <strong>{issue.category}</strong>
          <span title={issue.path}>{issue.path}</span>
          <small>
            {issue.message}
            {issue.code ? ` (OS ${issue.code})` : ""}
          </small>
        </article>
      ))}
      {Number(issues.omittedDetails) > 0 && (
        <p>
          {issues.omittedDetails} issue details were omitted after the retention
          cap.
        </p>
      )}
      <nav className="preview-pagination" aria-label="Issue pages">
        <button
          type="button"
          disabled={issuePageIndex === 0}
          onClick={onPrevPage}
        >
          Previous issues
        </button>
        <span>Page {issuePageIndex + 1}</span>
        <button
          type="button"
          disabled={!issues.nextCursor}
          onClick={onNextPage}
        >
          Next issues
        </button>
      </nav>
    </section>
  );
}
