// A single-use test peer. Both the GameStream discovery and mutually
// authenticated connection are confined to the local test process.
import { createCipheriv, createDecipheriv, createHash, randomBytes, sign, verify, X509Certificate } from 'node:crypto';
import { once } from 'node:events';
import { createServer } from 'node:http';
import { createServer as tlsServer } from 'node:https';
import { selfSignedLoopbackCertificate } from './check-provider-fixture.mjs';

const hash = (...parts) => createHash('sha256').update(Buffer.concat(parts)).digest();
const xml = data => '<root status_code="200">' + data + '</root>';
const paired = (tag, data) => xml('<paired>1</paired>' + (tag ? '<' + tag + '>' + data.toString('hex') + '</' + tag + '>' : ''));
const aes = (key, input, encrypt) => {
  const cipher = (encrypt ? createCipheriv : createDecipheriv)('aes-128-ecb', key, null);
  cipher.setAutoPadding(false);
  return Buffer.concat([cipher.update(input), cipher.final()]);
};

export async function sunshineLoopback(profile, { dropPairReceipt = false, refuseFirstConfirmation = false } = {}) {
  const tls = await selfSignedLoopbackCertificate(profile, 'sunshine');
  const serverCert = new X509Certificate(tls.cert);
  const secret = randomBytes(16), challenge = randomBytes(16);
  let pending, client, key, clientHash, requestName, verified = false;
  let challenges = 0, signatures = 0, applicationRequests = 0, revoked = false;
  const info = authorized => xml('<appversion>7.1.1.0</appversion><uniqueid>test-office</uniqueid>' +
    '<hostname>Sunshine Test</hostname><HttpsPort>' + secure.address().port + '</HttpsPort>' +
    '<PairStatus>' + Number(authorized) + '</PairStatus><state>SUNSHINE_SERVER_FREE</state>');
  const secure = tlsServer({...tls, requestCert:true, rejectUnauthorized:false}, (req,res) => {
    if (!verified || !client.raw.equals(req.socket.getPeerCertificate().raw ?? Buffer.alloc(0))) {
      res.writeHead(403).end();
      return;
    }
    const path = new URL(req.url, 'https://127.0.0.1').pathname;
    if (path === '/serverinfo' && revoked) res.end('<root status_code="401" status_message="Certificate verification failed."/>');
    else if (path === '/serverinfo') res.end(info(!(refuseFirstConfirmation && challenges === 1)));
    else if (path === '/pair') res.end(paired());
    else if (path === '/displays') res.end(JSON.stringify({status_code:200,displays:[]}));
    else if (path === '/applist') {
      // Stop before starting a player. There is no video source on the fixture.
      ++applicationRequests;
      res.end(xml(''));
    } else res.writeHead(404).end();
  });
  const server = createServer((req, res) => {
    const {pathname, searchParams:q} = new URL(req.url, 'http://127.0.0.1');
    const bytes = name => Buffer.from(q.get(name), 'hex');
    try {
      if (pathname === '/serverinfo') res.end(info(false));
      else if (pathname !== '/pair') res.writeHead(404).end();
      else if (q.get('phrase') === 'getservercert') {
        verified = false;
        ++challenges;
        requestName = q.get('clientname');
        client = new X509Certificate(bytes('clientcert'));
        pending = pin => {
          key = hash(bytes('salt'), Buffer.from(pin)).subarray(0,16);
          res.end(paired('plaincert',tls.cert));
        };
      } else if (q.has('clientchallenge')) {
        // Fixture and client both use 2048-bit RSA self-signed certificates.
        const digest = hash(aes(key, bytes('clientchallenge'), false), serverCert.raw.subarray(-256), secret);
        res.end(paired('challengeresponse', aes(key, Buffer.concat([digest, challenge]), true)));
      } else if (q.has('serverchallengeresp')) {
        clientHash = aes(key, bytes('serverchallengeresp'), false);
        res.end(paired('pairingsecret',Buffer.concat([secret, sign('sha256', secret, tls.key)])));
      } else if (q.has('clientpairingsecret')) {
        ++signatures;
        const answer = bytes('clientpairingsecret'), value = answer.subarray(0,16);
        verified = clientHash.equals(hash(challenge, client.raw.subarray(-256), value))
          && verify('sha256',value,client.publicKey,answer.subarray(16));
        // The host has committed the certificate but the last HTTP reply is lost.
        if (verified && dropPairReceipt) return res.destroy();
        res.end(verified ? paired() : xml('<paired>0</paired>'));
      } else res.writeHead(404).end();
    } catch {
      res.writeHead(400).end();
    }
  });
  try {
    for (const listener of [secure,server]) {
      listener.listen(0,'127.0.0.1');
      await once(listener,'listening');
    }
  } catch (error) {
    server.close(); secure.close();
    throw error;
  }
  return {
    port:server.address().port, approve:pin => pending(pin),
    revoke() { revoked = true; },
    get challenges() { return challenges; },
    get signatures() { return signatures; },
    get requestName() { return requestName; },
    get appRequests() { return applicationRequests; },
    close() {
      for (const listener of [server,secure]) {
        listener.closeAllConnections();
        listener.close();
      }
    },
  };
}
