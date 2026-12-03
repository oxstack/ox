// The lock-screen copy is fixed by the adapter, never supplied by the host,
// the caller or the app. It names no command, session, prompt or file.
export const NOTIFICATION_TITLE = 'OX needs your approval';
export const NOTIFICATION_BODY = 'Open OX to review this request.';

// Session copy is fixed per kind and matches the stateless APNs worker
// (`mobile-push-worker/src/worker.js`), so both delivery paths show the same
// words for the same event.
export const SESSION_COPY = Object.freeze({
  finished: Object.freeze({ title: 'OX finished a session', body: 'Open OX to see the result.' }),
  goal_reached: Object.freeze({ title: 'OX reached its goal', body: 'Open OX to see the result.' }),
  failed: Object.freeze({ title: 'An OX session failed', body: 'Open OX to see what happened.' }),
});
