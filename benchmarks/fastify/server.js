// Fastify equivalent of the benchmark routes (single process: Node's event loop is single-threaded; see README).
const fastify = require('fastify')({ logger: false });
fastify.get('/', async (req, reply) => reply.type('text/plain; charset=utf-8').send('Hello, World!'));
fastify.get('/json', async () => ({ message: 'Hello, World!' }));
fastify.get('/users/:id', {
  schema: { params: { type: 'object', properties: { id: { type: 'integer' } } }, querystring: { type: 'object', properties: { verbose: { type: 'boolean' } } } },
}, async (req) => ({ id: req.params.id, verbose: req.query.verbose === true }));
fastify.post('/items', {
  schema: { body: { type: 'object', required: ['name', 'qty'], properties: { name: { type: 'string', minLength: 1 }, qty: { type: 'integer', minimum: 1, maximum: 100 } } } },
}, async (req, reply) => reply.code(201).send({ id: 1, name: req.body.name, qty: req.body.qty }));
fastify.setNotFoundHandler((req, reply) => reply.code(404).send());
fastify.setErrorHandler((error, req, reply) => reply.code(error.validation ? 422 : 400).send());
fastify.listen({ port: Number(process.env.PORT || 8080), host: '127.0.0.1' });
