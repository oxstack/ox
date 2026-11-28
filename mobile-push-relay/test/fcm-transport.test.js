import assert from 'node:assert/strict';
import test from 'node:test';
import { InvalidInputError, TransportError } from '../src/errors.js';
import { createFcmHttpTransport } from '../src/fcm/transport.js';

/** A `fetch` response whose body is a real stream, as production has. */
function streamResponse({ status, chunks, headers = {}, onCancel }) {
  const encoder = new TextEncoder();
  let index = 0;
  return {
    status,
    headers: { get: (name) => headers[name.toLowerCase()] ?? null },
    body: new ReadableStream({
      pull(controller) {
        if (index >= chunks.length) {
          controller.close();
          return;
        }
        controller.enqueue(encoder.encode(chunks[index]));
        index += 1;
      },
      cancel() {
        if (onCancel) onCancel();
      },
    }),
  };
}

test('FCM transport posts to the fixed HTTP v1 endpoint and refuses redirects', async () => {
  const calls = [];
  const transport = createFcmHttpTransport({
    fetchImpl: async (url, options) => {
      calls.push({ url, options });
      return streamResponse({
        status: 200,
        chunks: ['{"name":"projects/ox-push-12345/messages/1"}'],
      });
    },
  });
  const response = await transport.send({
    projectId: 'ox-push-12345',
    accessToken: 'ya29.token',
    body: '{"message":{}}',
  });

  assert.equal(response.status, 200);
  assert.equal(response.bodyText, '{"name":"projects/ox-push-12345/messages/1"}');
  assert.equal(calls.length, 1);
  assert.equal(calls[0].url, 'https://fcm.googleapis.com/v1/projects/ox-push-12345/messages:send');
  assert.equal(calls[0].options.method, 'POST');
  assert.equal(calls[0].options.redirect, 'error');
  assert.equal(calls[0].options.headers.authorization, 'Bearer ya29.token');
  assert.equal(calls[0].options.body, '{"message":{}}');
});

test('FCM transport caps a streamed body before buffering it', async () => {
  let pulled = 0;
  let cancelled = false;
  const transport = createFcmHttpTransport({
    maxResponseBytes: 64,
    fetchImpl: async () => {
      const response = streamResponse({
        status: 429,
        chunks: ['y'.repeat(64), 'y'.repeat(64), 'y'.repeat(64)],
        headers: { 'retry-after': '11' },
        onCancel: () => {
          cancelled = true;
        },
      });
      const read = response.body.getReader.bind(response.body);
      response.body.getReader = () => {
        const reader = read();
        const pull = reader.read.bind(reader);
        reader.read = () => {
          pulled += 1;
          return pull();
        };
        return reader;
      };
      return response;
    },
  });
  const response = await transport.send({
    projectId: 'ox-push-12345',
    accessToken: 'ya29.token',
    body: '{}',
    timeoutMs: 1_000,
  });
  assert.equal(response.headers['retry-after'], '11');
  assert.equal(response.bodyText.length, 64);
  // One chunk fills the cap; the rest of the stream is never pulled.
  assert.equal(pulled, 1);
  assert.equal(cancelled, true);
});

test('FCM transport reports a timeout as a transport code, not a URL', async () => {
  const transport = createFcmHttpTransport({
    fetchImpl: async () => {
      const error = new Error('aborted');
      error.name = 'TimeoutError';
      throw error;
    },
  });
  await assert.rejects(
    transport.send({ projectId: 'ox-push-12345', accessToken: 'ya29.token', body: '{}' }),
    (error) => error instanceof TransportError && error.code === 'timeout',
  );
});

test('FCM transport reports a failed request without its detail', async () => {
  const transport = createFcmHttpTransport({
    fetchImpl: async () => {
      throw new TypeError(`redirect to https://evil.example/?token=${'ya29.token'}`);
    },
  });
  await assert.rejects(
    transport.send({ projectId: 'ox-push-12345', accessToken: 'ya29.token', body: '{}' }),
    (error) => {
      assert.ok(error instanceof TransportError);
      assert.equal(error.code, 'request');
      assert.ok(!error.message.includes('ya29.token'));
      return true;
    },
  );
});

test('FCM transport reports a body stream failure as a transport code', async () => {
  const transport = createFcmHttpTransport({
    fetchImpl: async () => ({
      status: 500,
      headers: { get: () => null },
      body: new ReadableStream({
        pull(controller) {
          controller.error(new Error('socket hang up'));
        },
      }),
    }),
  });
  await assert.rejects(
    transport.send({ projectId: 'ox-push-12345', accessToken: 'ya29.token', body: '{}' }),
    (error) => error instanceof TransportError && error.code === 'response_body',
  );
});
