// Install a deterministic vessel-like trace graph beside the retained mesh acceptance fixture.
const [base = 'http://127.0.0.1:9877', dataset = 'bjorn-mesh', segmentText = '5000'] = process.argv.slice(2);
const segments = Number(segmentText);
if (!Number.isInteger(segments) || segments < 1 || segments > 50_000) throw new Error('segment count must be 1..50000');
const json = async (url, options) => {
  const response = await fetch(url, options);
  const text = await response.text();
  if (!response.ok) throw new Error(`${response.status} ${url}: ${text}`);
  return text ? JSON.parse(text) : null;
};

(async () => {
  const root = `${base}/v1/datasets/${encodeURIComponent(dataset)}`;
  const image = await json(`${root}/image`);
  const layers = await json(`${root}/annotations`);
  for (const layer of layers.filter(layer => layer.name === 'benchmark-vessels')) {
    await json(`${root}/annotations/${layer.id}`, { method: 'DELETE' });
  }
  const layer = await json(`${root}/annotations`, {
    method: 'POST', headers: { 'content-type': 'application/json' },
    body: JSON.stringify({ name: 'benchmark-vessels', kind: 'annotation' }),
  });
  const nodes = [];
  const edges = [];
  for (let index = 0; index <= segments; index++) {
    const phase = index / 19;
    nodes.push({
      id: `n${index}`,
      position: [64 + 42 * Math.cos(phase), 64 + 42 * Math.sin(phase), 5 + (index % 53)],
      radius: 1.5,
    });
    if (index > 0) edges.push({ id: `e${index}`, source: `n${index - 1}`, target: `n${index}` });
  }
  const annotation = {
    geometry: { type: 'Point', coordinates: [0, 0] },
    label: 'benchmark vessel graph',
    locked: true,
    semantic: {
      kind: 'graph',
      data: {
        graphId: 'benchmark-vessels',
        coordinateSystem: {
          id: 'source', datasetId: dataset, sourceRevision: image.sourceRevision,
          axes: ['x', 'y', 'z'], units: [null, null, null], space: 'levelZeroVoxelCenter',
        },
        nodes, edges, enabled: true, showNodes: false, showThroughVolume: false,
        radiusUnit: 'voxel', description: `${segments} deterministic vessel-like segments`,
      },
    },
  };
  await json(`${root}/annotations/${layer.id}`, {
    method: 'POST', headers: { 'content-type': 'application/json' }, body: JSON.stringify(annotation),
  });
  process.stdout.write(`${JSON.stringify({ layer: layer.id, segments })}\n`);
})().catch(error => { console.error(error); process.exitCode = 1; });
