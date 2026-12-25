/** A heading whose letters rise into place one by one, as on the site. */
export function Title({ text }: { text: string }) {
  return (
    <h1 className="page-title" aria-label={text} key={text}>
      {[...text].map((letter, index) => (
        <span key={index} aria-hidden="true">
          <span style={{ animationDelay: `${index * 22}ms` }}>{letter === ' ' ? '\u00a0' : letter}</span>
        </span>
      ))}
    </h1>
  );
}
