export function EnvChangedNotice({ keys }: { keys: string[] }) {
  if (keys.length === 0) return <p className="help">No environment keys changed.</p>;

  return (
    <section className="env-changed" aria-labelledby="env-changed-title">
      <div className="env-changed-head">
        <h3 id="env-changed-title">
          {keys.length === 1 ? "Environment key changed" : "Environment keys changed"} ({keys.length})
        </h3>
        <p className="env-changed-note">Values stay hidden.</p>
      </div>
      <ul className="env-key-list">
        {keys.map((key) => <li key={key}><code>{key}</code></li>)}
      </ul>
    </section>
  );
}
