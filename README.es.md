# TeselaDB

**Español** · [English](README.md)

TeselaDB es una base de datos documental distribuida compatible con el protocolo de MongoDB 9.0. Tus aplicaciones siguen
usando los drivers oficiales de MongoDB, `mongosh` y las herramientas de base de datos de MongoDB, sin cambiar su código
ni sus opciones de conexión más allá de la dirección del nodo. También puedes leer tus colecciones con SQL y buscar en
tus textos por su significado con incrustaciones que calcula el propio clúster.

Un solo nodo ya es una base de datos completa. Añades nodos cuando necesitas más capacidad o quieres seguir trabajando
mientras uno de ellos está caído. TeselaDB se distribuye como un único binario para Linux y como imagen de Docker, que
es como funciona en macOS.

La web es [teseladb.com](https://teseladb.com), con la [documentación](https://teseladb.com/docs) y las
[descargas](https://teseladb.com/download). La imagen de Docker es
[`teseladb/teseladb`](https://hub.docker.com/r/teseladb/teseladb) en Docker Hub y
[`ghcr.io/teseladb/teseladb`](https://github.com/teseladb/teseladb/pkgs/container/teseladb) en GitHub.

## Inicio rápido

En unos cinco minutos instalas TeselaDB, arrancas un nodo en tu máquina y abres una sesión de `mongosh` en él.

Para seguirlo necesitas Linux en x86_64 o aarch64 con glibc 2.28 o posterior, con `curl` y
[`mongosh`](https://www.mongodb.com/docs/mongodb-shell/install/). En macOS o en cualquier otro sistema, ve directamente a
[Con Docker](#con-docker), que solo necesita Docker y `mongosh`.

### Paso 1. Instala el binario

El script de instalación descarga el binario de tu sistema y tu CPU, comprueba su SHA-256 y lo copia a
`/usr/local/bin`. Si tu usuario no puede escribir en esa carpeta, el script usa `sudo` y te pide la contraseña. Pon una
carpeta tuya en `TESELADB_INSTALL_DIR` para instalarlo allí, o una versión en `TESELADB_VERSION` para instalar esa.

```sh
curl -fsSL https://downloads.teseladb.com/install.sh | sh
```

### Paso 2. Comprueba la versión

Esta orden escribe la versión que instalaste, como `teseladb 0.3.0`. Si instalaste el binario en una carpeta tuya, esa
carpeta tiene que estar en tu `PATH` para que tu shell encuentre la orden.

```sh
teseladb --version
```

### Paso 3. Arranca el nodo en segundo plano

El nodo guarda sus datos en `./data` y escribe su log en `teseladb.log`. No necesitas ningún fichero de configuración,
porque el nodo se protege solo en su primer arranque en una carpeta vacía.

```sh
teseladb start --dbpath ./data > teseladb.log 2>&1 &
```

### Paso 4. Espera a que esté listo

Esta orden mira el log una vez por segundo y termina cuando el nodo escribe su línea `ready`.

```sh
until grep -q '^ready' teseladb.log; do sleep 1; done
```

### Lo que prepara el primer arranque

En su primer arranque en una carpeta vacía, el nodo activa TLS y los usuarios, crea una autoridad de certificación para
el clúster y una primera contraseña para el usuario `root`, y escribe las dos cosas en `./data`. Los pasos siguientes
usan estos dos ficheros para conectarse.

| Fichero | Qué contiene |
| --- | --- |
| `pki/ca.pem` | La autoridad de certificación del clúster. Los clientes la necesitan para confiar en el nodo. |
| `root-credentials.txt` | El usuario `root` y su primera contraseña. Solo tu usuario puede leer el fichero. |

El nodo escucha solo en `127.0.0.1`, así que ninguna otra máquina llega a él. Abre seis puertos, y cada uno tiene una
opción de `teseladb start` que lo cambia. Con la opción a `0` se apagan los puertos REST, SQL y Flight SQL.

| Puerto | Opción | Para qué |
| --- | --- | --- |
| 27017 | `--port` | Drivers, `mongosh` y las herramientas de base de datos, siempre con TLS |
| 27100 | `--peer-listen` | Tráfico entre nodos, con TLS mutuo |
| 27200 | `--admin-listen` | Administración con `teseladb admin`, `/metrics` y `/healthz` |
| 27080 | `--http-port` | API REST en `/v1` y servidor MCP en `/mcp` |
| 27300 | `--sql-port` | SQL para `psql` y las herramientas de BI, con TLS y de solo lectura |
| 27310 | `--flight-port` | Clientes de Arrow Flight SQL, con TLS |

### Paso 5. Lee la contraseña de root

Esta orden lee la contraseña del usuario `root` de `root-credentials.txt` en una variable de la shell, así que la
contraseña no aparece en tu pantalla.

```sh
ROOT_PASSWORD=$(sed -n 's/^password=//p' ./data/root-credentials.txt)
```

### Paso 6. Abre mongosh

Esta orden abre `mongosh` en el nodo con el usuario `root`, con TLS y con la autoridad de certificación del nodo.

```sh
mongosh "mongodb://root:$ROOT_PASSWORD@127.0.0.1:27017/?tls=true&tlsCAFile=./data/pki/ca.pem&authSource=admin"
```

### Paso 7. Pruébalo

En la sesión de `mongosh`, inserta dos pedidos y busca los que pasan de 20. El `find` devuelve el pedido de Ana, el único
con un total mayor que 20. El comando `sql` lee la misma colección como una tabla.

```js
db.orders.insertMany([
  { customer: "Ana", total: 30 },
  { customer: "Luis", total: 12 },
]);
db.orders.find({ total: { $gt: 20 } });
db.runCommand({ sql: "SELECT customer, total FROM orders WHERE total > $1", parameters: [20] });
```

### Conecta tu aplicación

Tu aplicación usa el driver oficial de MongoDB de su lenguaje con esta cadena de conexión, rellena con tu usuario, su
contraseña, la dirección del nodo y la ruta de `ca.pem`. Es la cadena de conexión de cualquier despliegue de MongoDB
con TLS.

```text
mongodb://<usuario>:<contraseña>@<dirección del nodo>:27017/?tls=true&tlsCAFile=<ruta de ca.pem>&authSource=admin
```

La cadena necesita `tls=true`, porque el puerto de clientes solo acepta TLS. El fichero `ca.pem` no es secreto, así que
puedes copiarlo a cada máquina donde corren tus aplicaciones. Para una aplicación, crea un usuario con solo los roles
que necesita y deja `root` para la administración.

### Con Docker

Con Docker no necesitas el binario ni glibc, porque el nodo corre en un contenedor de la imagen `teseladb/teseladb`.
Puedes seguir estos pasos en cualquier sistema con Docker, cada uno con una sola orden en la misma terminal.

#### Paso 1. Arranca el contenedor

Esta orden arranca un nodo en un contenedor llamado `teseladb`, guarda sus datos en el volumen `teseladb-data` y publica
el puerto de clientes. Con `-p 27017:27017` el puerto queda abierto en todas las interfaces de tu máquina, de modo que
otras máquinas de tu red llegan al nodo. Para dejar el puerto solo en tu máquina, escribe `-p 127.0.0.1:27017:27017` en
su lugar.

```sh
docker run -d --name teseladb \
  -p 27017:27017 \
  -v teseladb-data:/data \
  teseladb/teseladb:latest \
  start --dbpath /data --bind_ip 0.0.0.0
```

#### Paso 2. Espera a que esté listo

Esta orden mira el log del contenedor una vez por segundo y termina cuando el nodo escribe su línea `ready`.

```sh
until docker logs teseladb 2>&1 | grep -q '^ready'; do sleep 1; done
```

#### Paso 3. Lee la contraseña de root

Esta orden lee la contraseña del usuario `root` del fichero de credenciales del contenedor en una variable de la shell.

```sh
ROOT_PASSWORD=$(docker exec teseladb cat /data/root-credentials.txt | sed -n 's/^password=//p')
```

#### Paso 4. Copia la autoridad de certificación

`mongosh` corre fuera del contenedor. Necesita su propia copia de `ca.pem` para confiar en el nodo, y esta orden saca
el fichero del contenedor a la carpeta en la que estás.

```sh
docker cp teseladb:/data/pki/ca.pem ./ca.pem
```

#### Paso 5. Abre mongosh

Esta orden abre `mongosh` en el nodo con el usuario `root`, con TLS y con tu copia de `ca.pem`. Desde aquí puedes probar
los pedidos del [paso 7](#paso-7-pruébalo) de arriba.

```sh
mongosh "mongodb://root:$ROOT_PASSWORD@127.0.0.1:27017/?tls=true&tlsCAFile=./ca.pem&authSource=admin"
```

### Para y limpia

Sal de `mongosh` con `exit` y sigue la parte que corresponde a cómo arrancaste el nodo. Las órdenes quitan todo lo que
creó este inicio rápido.

#### Si usaste el binario

La primera orden para el nodo y la segunda borra su carpeta de datos y su log.

```sh
pkill -f "teseladb start --dbpath ./data"
rm -rf ./data teseladb.log
```

#### Si usaste Docker

Las órdenes quitan el contenedor, después su volumen con los datos y por último tu copia de `ca.pem`.

```sh
docker rm -f teseladb
docker volume rm teseladb-data
rm ./ca.pem
```

### Si algo falla

Si `mongosh` no se conecta, lee `teseladb.log`, o `docker logs teseladb` si usaste Docker. El nodo escribe ahí lo que
le falta. Si la conexión se rechaza, comprueba que la cadena tiene `tls=true` y la ruta correcta de `ca.pem`. Si el
script de instalación dice `there is no binary for` tu sistema, TeselaDB aún no tiene binario para él, y lo arrancas
con Docker como explica la sección anterior.

### Un clúster en tu máquina

`teseladb dev` arranca en tu máquina un clúster de desarrollo de 1 a 7 nodos, cada uno en su propio proceso, para que
pruebes lo que hace un clúster (rangos que se mueven, un nodo que se para) sin preparar varias máquinas.

```sh
teseladb dev --nodes 3
```

## SQL sobre tus colecciones

Puedes leer tus colecciones con SQL sin llevarlas a otro sistema. Cada base de datos es un esquema, cada colección es
una tabla y cada campo de primer nivel es una columna. Una sentencia nunca escribe: lee los mismos datos confirmados
que `find` y `aggregate`, y necesita el privilegio `find` sobre cada colección que lee.

Una sentencia entra por una de cinco vías, y todas comparten las sesiones, los cursores, los privilegios, el registro
de auditoría y los límites del inquilino.

| Vía | Cómo la usas |
| --- | --- |
| El comando `sql` | Desde cualquier driver o `mongosh`, en el puerto 27017. La respuesta es un cursor como el de `find`. |
| `POST /v1/sql` | Desde la API REST en el puerto 27080, con la respuesta en JSON o como flujo de Arrow |
| La herramienta `sql` | Desde un agente que usa el servidor MCP |
| Puerto 27300 | Desde `psql` y las herramientas de BI, con usuario y contraseña comprobados con SCRAM-SHA-256 |
| Puerto 27310 | Desde los clientes de Arrow Flight SQL |

El motor de SQL corre dentro del nodo. Una sentencia se reparte entre los núcleos de un nodo y entre los nodos del
clúster, y las ordenaciones, las uniones y las agregaciones grandes usan el disco cuando no caben en memoria. `EXPLAIN`
y `EXPLAIN ANALYZE` muestran el plan de una sentencia. Con `--archive-url` el clúster guarda los datos antiguos como
ficheros Parquet en un almacenamiento de objetos (S3 o una carpeta local), y SQL lee ese nivel frío junto con los datos
de los nodos.

El parámetro de clúster `sqlEnabled`, `true` por defecto, apaga SQL en todas las vías. En un clúster con algún nodo de
una versión anterior, el comando `sql` responde `CommandNotSupported` hasta que todos los nodos ejecutan una versión que
lo tiene.

## Incrustaciones y búsqueda por significado

Un campo `autoEmbed` en un índice `vectorSearch` hace que el nodo calcule el vector de un campo de texto cuando escribes
el documento y cuando buscas con una frase. Tu aplicación guarda texto y busca con texto, sin un servicio de modelos
aparte.

```js
db.articles.createSearchIndex("semantic", "vectorSearch", {
  fields: [{ type: "autoEmbed", path: "body", model: "teseladb/default", modality: "text", similarity: "cosine" }],
});
db.articles.aggregate([
  { $vectorSearch: { index: "semantic", path: "body", query: "cómo apago una máquina", numCandidates: 20, limit: 5 } },
]);
```

Cada modelo pertenece a uno de cuatro niveles, que fija dónde se calcula el vector y si el texto sale del clúster.

| Nivel | Modelo | Dónde se calcula el vector | El texto sale del clúster |
| --- | --- | --- | --- |
| 0 | Ninguno: tu aplicación trae el vector | Fuera de TeselaDB | No |
| 1 | Un modelo estático, como `teseladb/default`, que va en el binario | Cada copia del rango, al aplicar la escritura, con los mismos bits en cualquier CPU | No |
| 2 | Un codificador o un codificador cruzado cargado en el clúster | Los hilos de inferencia del líder del rango (`--inference-threads`) | No |
| 3 | Un modelo de un proveedor externo | El proveedor, por HTTPS | Sí |

- El nivel 1 funciona en un nodo arrancado sin opciones. Los niveles 2 y 3 calculan el vector en el líder del rango,
  que lo replica por el log.
- El clúster solo nombra los modelos de una lista cerrada, con nombres `teseladb/`, y comprueba con esa lista el
  SHA-256 de cada modelo que cargas. `listEmbeddingModels` y `teseladb admin model list` muestran el catálogo, y
  `teseladb admin model load` y `teseladb admin model drop` lo cambian. `teseladb admin embedding provider set`,
  `show` y `clear` gestionan los proveedores de un inquilino.
- Por defecto una búsqueda espera a que el índice haya calculado lo confirmado hasta la marca de la consulta. Con
  `readAt: "indexed"` lee lo que el índice ya tiene, sin esperar.
- Con `chunking`, el índice parte un campo largo en pasajes con la estrategia `fixed`, `sentence`, `structure`
  (Markdown o HTML) o `array`. Cada documento sale una vez, y `{$meta: "vectorSearchPassage"}` da el pasaje que coincidió
  con sus posiciones dentro del campo.
- `$rerank` reordena los resultados con un codificador cruzado del catálogo o con un modelo de rerank de tu proveedor.
- `POST /v1/embeddings` devuelve a tu aplicación los vectores de un modelo del catálogo, y el servidor MCP tiene las
  herramientas `semantic-search` y `hybrid-search`.
- `$listSearchIndexes` muestra, para cada índice `autoEmbed`, el modelo que fijó, su retraso y si alguno de sus modelos
  manda texto fuera del clúster.

SQL lee un campo vectorial como una columna `VECTOR(n)`. Tiene las funciones de distancia `vec_cosine_distance`,
`vec_l2_distance` y `vec_inner_product`, las funciones `embed()`, `rerank()` y `chunks()`, y las funciones de tabla
`vector_search()`, `text_search()` y `hybrid_search()`. Un `ORDER BY` por la distancia del índice con `LIMIT k` baja al
índice vectorial de cada rango.

```sql
SELECT _id, passage_text FROM vector_search('articles', 'semantic', 'apagar una máquina', 5);
```

## API REST y servidor MCP

Cada nodo sirve también una API REST y un servidor MCP en el puerto 27080, con las mismas órdenes y los mismos permisos
que el protocolo. Este ejemplo lo hace todo con Docker: arranca un nodo con ese puerto publicado, crea una clave de API
y llama a los dos.

### Arranca un nodo con el puerto REST

```sh
docker run -d --name teseladb -p 27017:27017 -p 27080:27080 -v teseladb-data:/data \
  teseladb/teseladb:latest start --dbpath /data --bind_ip 0.0.0.0
until docker logs teseladb 2>&1 | grep -q '^ready'; do sleep 1; done
docker cp teseladb:/data/pki/ca.pem ./ca.pem
```

### Crea una clave de API

`teseladb admin` corre dentro del contenedor y escribe la clave nueva, que esta orden guarda en una variable de la shell.
La clave tiene los roles del usuario `root`. Para una aplicación, crea un usuario con solo los roles que necesita y una
clave para él.

```sh
export TESELADB_API_KEY=$(docker exec teseladb teseladb admin --dbpath /data apikey create --user root --db admin)
```

### Llama a la API REST

Cada ruta es la orden del mismo nombre. La primera llamada inserta un pedido, la segunda lo encuentra y la tercera lee
la colección con SQL.

```sh
curl --cacert ca.pem -X POST https://127.0.0.1:27080/v1/databases/shop/collections/orders/insertOne \
  -H "Authorization: Bearer $TESELADB_API_KEY" -H "Content-Type: application/json" \
  -d '{"document": {"customer": "Ana", "total": 30}}'
curl --cacert ca.pem -X POST https://127.0.0.1:27080/v1/databases/shop/collections/orders/find \
  -H "Authorization: Bearer $TESELADB_API_KEY" -H "Content-Type: application/json" -d '{"filter": {}}'
curl --cacert ca.pem -X POST https://127.0.0.1:27080/v1/sql \
  -H "Authorization: Bearer $TESELADB_API_KEY" -H "Content-Type: application/json" \
  -d '{"sql": "SELECT customer, total FROM orders", "database": "shop"}'
```

### Conecta un agente de IA por MCP

El servidor MCP tiene las herramientas de base de datos de MongoDB MCP Server, con los mismos nombres y argumentos
(`find`, `aggregate`, `count`, `collection-schema` y el resto), y además `sql`, `semantic-search` y `hybrid-search`.
Arranca en solo lectura: las herramientas que escriben aparecen cuando las activas con el parámetro de clúster
`mcpOptions`. Un cliente MCP puede hablar con `https://<nodo>:27080/mcp` con la clave en `Authorization: Bearer`, o
lanzar el servidor por stdio. Con Docker, esta es la entrada para los `mcpServers` de tu cliente, como Claude Desktop,
Claude Code o Cursor; cambia `tdb_…` por tu clave.

```json
{
  "mcpServers": {
    "teseladb": {
      "command": "docker",
      "args": ["exec", "-i", "-e", "TESELADB_API_KEY", "teseladb", "teseladb", "mcp",
               "--uri", "https://127.0.0.1:27080", "--tlsCAFile", "/data/pki/ca.pem"],
      "env": { "TESELADB_API_KEY": "tdb_…" }
    }
  }
}
```

La [referencia de la API REST](https://teseladb.com/es/docs/reference/rest-api) y la
[página del servidor MCP](https://teseladb.com/es/docs/ai/mcp-server) explican cada ruta y cada herramienta.

## Instalación

| Plataforma | Cómo instalarlo |
| --- | --- |
| Linux x86_64 o aarch64 con glibc 2.28 o posterior | El script de arriba, o el archivo de tu plataforma en [Releases](https://github.com/teseladb/teseladb/releases) |
| macOS, o cualquier sistema con Docker | `docker pull teseladb/teseladb:latest` desde Docker Hub, o `docker pull ghcr.io/teseladb/teseladb:latest` desde GitHub |

Cada archivo de Releases va con su fichero `.sha256`. Para comprobar un archivo a mano, ejecuta esto en la carpeta
donde descargaste los dos ficheros.

```sh
shasum -a 256 -c teseladb-0.3.0-linux-x86_64.tar.gz.sha256
```

## Tus clientes de MongoDB funcionan tal cual

Para tu aplicación, un nodo de TeselaDB es como el router de un clúster de MongoDB con sharding. Los drivers lo
encuentran con el mismo saludo `hello` y le mandan los mismos comandos, así que el código que escribiste para MongoDB
funciona sin cambios. Cada comportamiento se comprueba contra un servidor MongoDB 9.0 real, comando a comando y código
de error a código de error. Donde TeselaDB responde distinto, la documentación da la diferencia y su motivo en sus
[páginas de compatibilidad](https://teseladb.com/docs).

## Cómo está hecha y cómo se compara con MongoDB

TeselaDB está escrita en Rust, sin bibliotecas de terceros y sin nada tomado del servidor de MongoDB. Su motor de
almacenamiento, el consenso Raft, el motor de consultas, TLS, X.509 y BSON son código propio, hecho a partir de los
estándares y las especificaciones públicas. El motor de entrada y salida por núcleo, el motor de SQL y el ejecutor de
los modelos de nivel 2 portan el código de proyectos de código abierto cuya licencia lo permite. Cada crate que lleva
ese código nombra su origen en un fichero `NOTICE`.

Cada colección se divide en rangos de claves. Cada rango es un pequeño grupo replicado con su propio log de Raft, así
que una escritura va al líder de su rango y se aplica cuando la mayoría de las copias de ese rango la tiene. Dentro de
cada nodo corre un hilo en cada núcleo de la CPU, dueño de sus rangos, sin cerrojos compartidos entre núcleos. Toda la
lógica son máquinas de estados sin entrada ni salida propias, y eso permite que un simulador determinista ejecute un
clúster entero con el código de producción, repita cualquier fallo desde su semilla y compruebe el resultado.

### TeselaDB frente a MongoDB 9.0

Esta es la comparación de la web, con cada función de los dos y lo que solo trae TeselaDB. Las filas van de lo que tu
código usa a diario a lo que protege tus datos.

| Área | Función | MongoDB 9.0 | TeselaDB | Descripción |
| --- | --- | --- | --- | --- |
| Aplicación | Drivers y mongosh | Sí | Sí | TeselaDB implementa el protocolo de MongoDB 9.0, así que solo cambias la cadena de conexión. |
| Aplicación | Consultas y agregaciones | Sí | Sí | La batería de compatibilidad compara cada respuesta con la de un servidor MongoDB real. |
| Aplicación | Transacciones entre nodos | Sí | Sí | Una transacción lee una sola instantánea aunque toque rangos de varios nodos. |
| Aplicación | Índices únicos en todo el clúster | No | Sí | La unicidad vale en todo el clúster. En MongoDB, con shards, solo vale en cada shard salvo que el índice empiece por la shard key. |
| Aplicación | Change streams | Sí | Sí | Tu código de change streams funciona sin cambios. |
| Búsqueda e IA | `$search` sin proceso aparte | No | Sí | Los índices de búsqueda se guardan con cada rango. En MongoDB, `$search` lo sirve mongot, un proceso aparte que en Atlas se gestiona por ti. |
| Búsqueda e IA | `$vectorSearch` sin proceso aparte | No | Sí | Como cada rango guarda su grafo HNSW, una búsqueda lee la misma instantánea que el resto de la consulta. En MongoDB, en cambio, la sirve mongot. |
| Búsqueda e IA | Búsqueda sobre lo recién escrito | No | Sí | Una búsqueda encuentra todas las escrituras confirmadas antes de empezar. En MongoDB, el índice de búsqueda se pone al día con retraso. |
| Búsqueda e IA | Embeddings con modelos de IA en el nodo | No | Sí | Cada nodo calcula los vectores dentro del binario al escribir y al buscar con texto. En MongoDB, `autoEmbed` los calcula con los modelos de un proveedor externo. |
| Búsqueda e IA | `$rerank` con modelos en el nodo | No | Sí | Los modelos que reordenan resultados corren en el propio nodo, con sus hilos y su memoria. En MongoDB, `$rerank` usa los modelos de un proveedor externo. |
| Búsqueda e IA | Servidor MCP en cada nodo | No | Sí | Arranca en solo lectura, así que sus herramientas de agregación rechazan `$out` y `$merge`. En MongoDB, en cambio, el servidor MCP es un programa aparte. |
| SQL y API | SQL para herramientas de BI y Flight SQL | No | Sí | Cada nodo responde SQL de solo lectura a tus herramientas de BI. En MongoDB, el SQL llega por Atlas SQL o por el BI Connector. |
| SQL y API | API REST con OpenAPI | No | Sí | Cada nodo sirve la API descrita con OpenAPI. El servidor de MongoDB no tiene API REST. |
| Operación | Reparto sin elegir shard key | No | Sí | Cada colección se parte en rangos que se mueven solos por tamaño y por carga. En MongoDB, para repartir una colección tienes que elegir su shard key. |
| Operación | Un solo binario en todos los nodos | No | Sí | Cualquier nodo enruta las consultas, sin mongos ni config servers que desplegar aparte. |
| Operación | mongodump y mongorestore | Sí | Sí | Sirven para tus copias y para migrar desde MongoDB. |
| Operación | Herramientas de replica set | Sí | Sí | Funcionan al activar el modo de replica set en el clúster. |
| Seguridad | TLS y usuarios desde el primer arranque | No | Sí | El primer arranque crea la PKI del clúster y el usuario root. En MongoDB, TLS y usuarios se activan en la configuración. |
| Seguridad | Cifrado en disco en todas las ediciones | No | Sí | Viene en el binario y, sin `--encryptionKeyFile`, toma la clave de la PKI del clúster. En MongoDB solo lo trae la edición Enterprise. |

### Diferencias del diseño interno

| | MongoDB | TeselaDB |
| --- | --- | --- |
| Papeles | Un replica set tiene un primario; un clúster con sharding añade routers `mongos` y servidores de configuración | Todos los nodos ejecutan el mismo binario con el mismo papel. Cualquier nodo atiende clientes |
| Replicación | Un oplog por replica set, copiado desde el primario | Un log de Raft por rango, así que los líderes de rangos distintos pueden estar en nodos distintos |
| Crecer | Eliges una clave de sharding y pones en marcha el balanceador | Los rangos se dividen al crecer o al tener mucha carga y se fusionan al quedarse pequeños. Sus copias y sus líderes se reparten entre los nodos por carga |
| Lecturas con `readConcern: "local"` | Pueden devolver una escritura `w: 1` que una conmutación por error deshace después | Solo devuelven escrituras que tiene la mayoría de las copias |
| Índices de búsqueda | Se actualizan después de la escritura, con consistencia eventual | Una búsqueda lee la misma instantánea que los documentos que devuelve, y espera a que el índice llegue a ella |
| Primer arranque | Sin TLS ni usuarios hasta que los configuras | TLS y usuarios activos desde el primer arranque |

## Funciones

Todo lo de esta lista está en la versión 0.3.0, agrupado por la parte de la base de datos a la que pertenece. La
[documentación](https://teseladb.com/es/docs) explica cómo usarlo.

### Documentos, consultas e índices

- CRUD con todos los operadores de consulta y de actualización, validación de esquema, sesiones, cursores y escrituras
  reintentables.
- Transacciones distribuidas con aislamiento por instantánea entre rangos y nodos, y consistencia causal.
- Todos los tipos de índice de MongoDB 9.0 (de un campo, compuestos, multiclave, de texto, geoespaciales, hash,
  comodín, parciales, dispersos, TTL y únicos). Los índices son globales y consistentes con los documentos, y un índice
  único vale para todo el clúster.
- Un planificador de consultas con caché de planes y `explain`. El framework de agregación, con sus etapas y sus
  expresiones, se reparte entre los núcleos y los nodos que tienen los datos.
- Vistas, colecciones limitadas, colecciones de series temporales y colecciones agrupadas.
- `$where`, `$function`, `$accumulator` y `mapReduce` ejecutan JavaScript en el servidor, con un intérprete propio.
- Change streams con pre-imágenes, tokens de reanudación y un solo orden para todo el clúster.

### Búsqueda

- `$text`, `$search`, `$searchMeta` y `$vectorSearch`, dentro del mismo binario. Los segmentos de búsqueda van por
  rango, con puntuación BM25 para el texto y grafos HNSW para los vectores, y cada copia de un rango construye su propio
  índice a partir del log replicado.
- Incrustaciones calculadas en el clúster, pasajes, `$rerank` y búsqueda con texto, como explica
  [Incrustaciones y búsqueda por significado](#incrustaciones-y-búsqueda-por-significado).

### SQL

- SQL de solo lectura sobre las colecciones, por el comando `sql`, la API REST, MCP, el puerto de las herramientas de
  BI y Arrow Flight SQL, como explica [SQL sobre tus colecciones](#sql-sobre-tus-colecciones).
- Un nivel frío de ficheros Parquet en un almacenamiento de objetos que SQL lee con el resto de los datos.

### Clúster y operación

- Multi-Raft por rangos, con lecturas con concesión, rangos que se dividen y se fusionan según su tamaño y su carga, y
  líderes y copias repartidos entre los nodos. Los nodos se unen con `--join`, y `--non-voting` añade un nodo que guarda
  copias sin votar.
- `teseladb admin` lista los nodos y los rangos, divide, fusiona y mueve rangos, vacía y quita nodos, rota
  certificados y lee y cambia los parámetros del clúster.
- Copias de seguridad consistentes de todo el clúster con `teseladb admin backup`, del momento actual o de una marca
  anterior con `--at`, y `teseladb admin restore`.
- Shard keys, zonas, chunks y resharding para las aplicaciones que los usan, y un modo replica set para las
  herramientas que lo esperan, con `local.oplog.rs` y `applyOps`.
- `/metrics` y `/healthz` en el puerto de administración.

### Seguridad

- TLS 1.3 propio en todos los puertos, una autoridad de certificación creada en el primer arranque y TLS mutuo entre
  nodos.
- Autenticación con SCRAM-SHA-256, SCRAM-SHA-1, X.509, PLAIN contra LDAP, GSSAPI con Kerberos, MONGODB-AWS y
  MONGODB-OIDC. Usuarios y los roles integrados y propios de MongoDB.
- Cifrado en reposo, con su clave de la PKI del clúster, de un fichero (`--encryptionKeyFile`) o de un servidor KMIP,
  y registro de auditoría.
- La parte del servidor de Queryable Encryption y del cifrado de campos en el cliente.

### API REST y MCP

- Una API REST descrita con OpenAPI 3.1 y un servidor MCP para agentes de IA, los dos por HTTPS en el puerto 27080 con
  claves de API, certificados de cliente o tokens OIDC. Lo explica [API REST y servidor MCP](#api-rest-y-servidor-mcp).

### Ejecución y almacenamiento

- Un hilo por cada núcleo de la CPU es dueño de sus datos y habla con los demás por colas sin cerrojos. El motor hace
  su propia entrada y salida de disco y de red con `io_uring`, con los ficheros abiertos con `O_DIRECT` y su propia
  caché de bloques.
- Los documentos viven en un árbol LSM propio, con versiones MVCC, compresión de bloques (zlib por defecto, y zstd y LZ4
  como opciones), filtros e índices aprendidos sobre los bloques de cada fichero, y mapas de zonas que permiten a los
  recorridos saltar bloques.

### Verificación

Estas herramientas comprueban TeselaDB mientras se desarrolla, y ninguna va en el binario que instalas.

- Un simulador determinista que provoca particiones de red, mensajes perdidos y desordenados, escrituras a medias y
  caídas, repite cualquier fallo desde su semilla y comprueba la linealizabilidad.
- Modelos TLA+ de los protocolos del sistema, comprobados con TLC.
- Pruebas diferenciales de las consultas contra un servidor MongoDB 9.0 real, y del SQL contra resultados de
  referencia.

## Estructura del repositorio

```text
crates/   las bibliotecas del workspace: lógica sin E/S, entrada y salida, el motor de SQL, el ejecutor de modelos y el servidor
tools/    herramientas de desarrollo que no van en el binario: el simulador, el benchmark y los generadores de tablas
scripts/  puertas de calidad y scripts de publicación
spec/tla/ modelos TLA+
docs/     notas de arquitectura para quien mantiene el código, como la del SQL nativo (docs/native-sql.md, en inglés)
docker/   la imagen de publicación
```

## Compilar y probar

`rust-toolchain.toml` fija Rust 1.98.0, que `rustup` instala por ti en la primera compilación. El workspace no tiene
dependencias de terceros, así que compila sin red. Estas tres órdenes compilan el servidor, pasan los tests y pasan las
puertas rápidas.

```sh
cargo build --release -p teseladb-server
cargo test --workspace
scripts/ci.sh --quick    # formato, Clippy, comprobación de dependencias y tests
```

`scripts/ci.sh` sin argumentos pasa todas las puertas: formato, Clippy en el host y en x86_64, la comprobación de
dependencias, `shellcheck`, los tests, los cortes sobre un disco simulado y sobre uno real, la puerta de cobertura del
95 % por crate, el simulador y TLC. La ejecución completa usa Docker para los tests de x86_64 y para `shellcheck`.

Para informar de un problema o hacer una pregunta, abre una issue en este repositorio. [CONTRIBUTING.md](CONTRIBUTING.md)
explica (en inglés) cómo proponer un cambio.

## Licencia

TeselaDB tiene el código disponible con la [Business Source License 1.1](LICENSE). Fuera de producción puedes cambiar el
código y redistribuirlo sin límites. El uso en producción es gratis, también el comercial, mientras tus nodos sumen 64 GB
de RAM y 16 vCPU o menos y tu organización haya facturado menos de 1.000.000 € en su último ejercicio. El uso en
producción por encima de esos límites necesita una licencia comercial de VIUZI ESP S.L. Ofrecer TeselaDB a terceros como
servicio de base de datos la necesita siempre, sea cual sea tu tamaño. Cuatro años después de publicarse cada versión,
esa versión pasa también a la Apache License, Version 2.0. [COMMERCIAL.md](COMMERCIAL.md) explica las condiciones en
lenguaje llano (en inglés).
