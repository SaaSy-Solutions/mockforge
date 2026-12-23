/**
 * What turning auth on does. A mock the registry holds a current copy of the
 * spec for keeps serving that copy; any other mock restarts and loads its
 * spec from the source again.
 */
export function turnOnAuthMessage(deployment: { status: string; spec_declares_security?: boolean | null }): string {
  const rejects = 'Calls without the credentials declared in the spec will get HTTP 401.';
  if (deployment.spec_declares_security == null) {
    return 'Turn on auth and redeploy this mock? It restarts and loads its spec again from its URL or upload, '
      + `so any change to the spec since the last deploy takes effect too. ${rejects}`;
  }
  if (deployment.status === 'active') {
    return `Turn on auth for this mock? It takes effect right away and keeps serving the spec it has now. ${rejects}`;
  }
  return `Turn on auth and redeploy this mock from the spec it last deployed? ${rejects}`;
}
